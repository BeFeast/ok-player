//! Playlist model — port of `src/OkPlayer.Core/Playlist.cs`; the C# suite in
//! `tests/OkPlayer.Tests/PlaylistTests.cs` is the executable spec. The port also absorbs the
//! Linux shell's playlist engine — queue insert modes, drag reorder, row removal, wrap-always
//! transport navigation and the auto-advance toggle — so the whole repeat/shuffle/queue/advance
//! state machine lives here and a shell only renders the list and drives the player.
//!
//! Navigation reads the neighbour in the active *play order* (shuffled or natural), wrapping
//! when Repeat=All; auto-advance additionally honours Repeat=One by replaying the current item.
//! The cursor moves only through [`Playlist::set_current`] / [`Playlist::set_current_index`]
//! (and the stepping helpers built on them), so a caller can peek-then-open without desyncing.
//! See `docs/core-compatibility.md` for the intentional divergences from the C# module.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::media_formats;
use crate::natural_compare;

/// How the playlist behaves at its ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    /// Stop at the last item.
    #[default]
    Off,
    /// Replay the current item on auto-advance.
    One,
    /// Wrap around (last → first, first → last).
    All,
}

impl RepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::One,
            Self::One => Self::All,
            Self::All => Self::Off,
        }
    }

    /// Stable identifier persisted in settings (never localized).
    pub fn settings_value(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::One => "one",
            Self::All => "all",
        }
    }

    pub fn from_settings_value(value: &str) -> Self {
        match value {
            "one" => Self::One,
            "all" => Self::All,
            _ => Self::Off,
        }
    }
}

/// Where queued media lands relative to the current item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueInsertMode {
    /// Add to the end of the playlist, skipping entries already queued.
    Append,
    /// Insert right after the current item, moving already-queued entries there.
    PlayNext,
}

/// One playlist entry: a local media file or a stream URL.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum PlaylistItem {
    Local(PathBuf),
    Url(String),
}

impl PlaylistItem {
    /// Restore the stable media identity persisted by History.
    ///
    /// URLs are kept byte-for-byte so query parameters required by an extractor or
    /// direct-media endpoint survive a restart. Everything else remains a local path;
    /// this deliberately does not require the path to exist because availability is a
    /// shell concern and removable media may be offline while history is loaded.
    pub fn from_history_key(key: &str) -> Self {
        if let Some(path) = decode_path_key(key) {
            return Self::Local(path);
        }
        if media_formats::is_playable_url(Some(key)) {
            Self::Url(key.to_owned())
        } else {
            Self::Local(PathBuf::from(key))
        }
    }

    /// Stable key used by the shared history document. URLs are kept byte-for-byte and a
    /// local path that is valid UTF-8 is its own string, as History has always stored them.
    /// A Unix path that is not valid UTF-8 is stored exactly (#1056): `file://` and the path
    /// with each byte that is not UTF-8, and every `%`, written as `%XX`. Read it back with
    /// [`Self::from_history_key`]; show it with [`history_key_display`].
    pub fn history_key(&self) -> String {
        match self {
            Self::Local(path) => local_history_key(path),
            Self::Url(url) => url.clone(),
        }
    }

    /// Wrap a local path if it has a recognized media extension.
    pub fn local(path: PathBuf) -> Option<Self> {
        media_formats::is_media(&path).then_some(Self::Local(path))
    }

    /// Parse one already-resolved M3U entry (see [`crate::m3u::parse`]) into an item, dropping
    /// entries that are neither a playable URL nor a media file.
    pub fn from_m3u_entry(entry: &str) -> Option<Self> {
        if media_formats::is_playable_url(Some(entry)) {
            return Some(Self::Url(entry.to_owned()));
        }

        Self::local(PathBuf::from(entry))
    }

    /// Whether a queue request (Add to Up Next / Play Next) may insert this entry.
    ///
    /// A local file needs a recognized media extension, the rule the local load path applies.
    /// A URL must be a credential-free `http`/`https` URL with a host, the rule media downloads
    /// apply. Every other scheme stays out of the queue even when mpv could open it: an
    /// mpv-internal protocol (`edl://`, `lavfi://`, `memory://`), a share (`smb://`), or a nested
    /// `ok-player://` request would otherwise reach the engine when the queue advances to it.
    pub fn is_queueable(&self) -> bool {
        match self {
            Self::Local(path) => media_formats::is_media(path),
            Self::Url(url) => crate::media_download::validate_public_http_url(url).is_ok(),
        }
    }

    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Url(url) => Some(url),
            Self::Local(_) => None,
        }
    }

    /// Whether this entry is the loaded media, given what the player reports as current.
    pub fn is_current(&self, current_file: Option<&Path>, current_url: Option<&str>) -> bool {
        match self {
            Self::Local(path) => current_file.is_some_and(|current| current == path),
            Self::Url(url) => current_url.is_some_and(|current| current == url),
        }
    }

    /// Short human-readable label: the file name, or the last URL segment.
    ///
    /// A direct media URL shows its media file name without the query or fragment and with
    /// percent-escapes undone (`…/My%20Clip.MOV?token=…` → `My Clip.MOV`), so a queued link
    /// reads like the local file it names. Other URLs (extractor pages, bare hosts) keep the
    /// raw last segment, whose query is often the only part that tells two entries apart.
    pub fn display_name(&self) -> String {
        match self {
            Self::Local(path) => path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| path.display().to_string()),
            Self::Url(url) => match media_formats::direct_media_url_name(url) {
                // A name a label cannot show (not UTF-8, or control characters) keeps the raw
                // segment, still without the query.
                Some(name) => String::from_utf8(name)
                    .ok()
                    .filter(|name| !name.chars().any(char::is_control))
                    .or_else(|| media_formats::url_last_segment(url).map(str::to_owned))
                    .unwrap_or_else(|| url.to_owned()),
                None => url
                    .rsplit('/')
                    .next()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| url.to_owned()),
            },
        }
    }

    /// Full path or URL, for tooltips and secondary labels.
    pub fn display_location(&self) -> String {
        match self {
            Self::Local(path) => path.display().to_string(),
            Self::Url(url) => url.to_owned(),
        }
    }

    /// The line this entry serializes to in an M3U document.
    pub fn m3u_entry(&self) -> String {
        match self {
            Self::Local(path) => path.to_string_lossy().into_owned(),
            Self::Url(url) => url.to_owned(),
        }
    }

    // Natural-sort key; matches the C# module sorting full path strings.
    fn order_key(&self) -> Option<&str> {
        match self {
            Self::Local(path) => path.to_str(),
            Self::Url(url) => Some(url.as_str()),
        }
    }
}

// Non-zero fallback so shuffle stays usable when a shell never seeds (xorshift locks on zero;
// next_shuffle_value guards that too, but a distinctive default keeps sequences well-mixed).
const DEFAULT_SHUFFLE_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// The row that follows a current one that was withdrawn: see [`Playlist::withdraw_matching`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Follower {
    pub index: usize,
    /// Nothing came after the withdrawn row, so this is the first one again.
    pub wraps: bool,
}

/// A playlist: the items in a stable identity order, a cursor, and the play modes (repeat,
/// shuffle, auto-advance). Pure and testable — no player, filesystem, or clock access; a shell
/// feeds loads/clicks in and reads which item to hand the player.
#[derive(Clone, Debug)]
pub struct Playlist {
    /// Items in identity order (natural-sorted for a folder, document order for an M3U).
    items: Vec<PlaylistItem>,
    /// Saved display names belong to occurrences, not to media identities.
    /// Empty for ordinary playlists, otherwise aligned with `items`.
    labels: Vec<Option<String>>,
    /// Playback order: indices into `items` (identity unless shuffled, current kept first).
    order: Vec<usize>,
    /// Index into `items` of the playing entry.
    current_index: Option<usize>,
    repeat: RepeatMode,
    shuffle: bool,
    auto_advance: bool,
    shuffle_seed: u64,
}

impl Default for Playlist {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            labels: Vec::new(),
            order: Vec::new(),
            current_index: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            auto_advance: true,
            shuffle_seed: DEFAULT_SHUFFLE_SEED,
        }
    }
}

impl Playlist {
    /// Build a playlist with the cursor on `current` (if present). `sort` natural-sorts the
    /// items (the folder case); pass `false` to keep the given order (an M3U's order matters).
    pub fn from_items(
        items: Vec<PlaylistItem>,
        current: Option<&PlaylistItem>,
        sort: bool,
    ) -> Self {
        let mut playlist = Self {
            items,
            ..Self::default()
        };
        if sort {
            playlist.items.sort_by(|left, right| {
                natural_compare::compare(left.order_key(), right.order_key())
            });
        }
        playlist.current_index = current.and_then(|current| playlist.index_of(current));
        playlist.rebuild_order();
        playlist
    }

    /// Seed the shuffle RNG (a shell passes entropy such as the clock; tests pass a constant).
    pub fn reseed(&mut self, seed: u64) {
        self.shuffle_seed = seed;
    }

    pub fn items(&self) -> &[PlaylistItem] {
        &self.items
    }

    /// Optional positional labels, in the same order as the visible rows.
    pub fn labels(&self) -> &[Option<String>] {
        &self.labels
    }

    /// Replace all labels, including when reopening identical sources.
    pub fn set_labels(&mut self, labels: Vec<Option<String>>) {
        self.labels = if labels.len() == self.items.len() && labels.iter().any(Option::is_some) {
            labels
        } else {
            Vec::new()
        };
    }

    pub fn get(&self, index: usize) -> Option<&PlaylistItem> {
        self.items.get(index)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn current(&self) -> Option<&PlaylistItem> {
        self.current_index.and_then(|index| self.items.get(index))
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    /// Shuffle the play order (the current item stays first); turning it off restores the
    /// identity order.
    pub fn set_shuffle(&mut self, shuffle: bool) {
        if self.shuffle != shuffle {
            self.shuffle = shuffle;
            self.rebuild_order();
        }
    }

    /// The actual permutation, distinct from the rows displayed in Up Next.
    pub fn shuffled_order(&self) -> Option<&[usize]> {
        self.shuffle.then_some(&self.order)
    }

    /// Adopt an existing play order without drawing a new one. It must be a permutation
    /// of the item indices, or empty for the natural order.
    pub fn restore_shuffle(&mut self, order: Vec<usize>) {
        self.shuffle = !order.is_empty();
        self.order = if self.shuffle {
            order
        } else {
            (0..self.len()).collect()
        };
    }

    pub fn auto_advance(&self) -> bool {
        self.auto_advance
    }

    /// Linux extension over the C# module: gates end-of-file advancement (but not Repeat=One,
    /// which replays regardless). Defaults to on, which is the fixed C# behavior.
    pub fn set_auto_advance(&mut self, auto_advance: bool) {
        self.auto_advance = auto_advance;
    }

    /// The next item in play order without moving the cursor (wraps when Repeat=All), or `None`
    /// at the end. Repeat=One does not affect manual next — see [`Self::auto_advance_target`].
    pub fn peek_next(&self) -> Option<&PlaylistItem> {
        self.neighbour(1).map(|index| &self.items[index])
    }

    pub fn peek_prev(&self) -> Option<&PlaylistItem> {
        self.neighbour(-1).map(|index| &self.items[index])
    }

    pub fn has_next(&self) -> bool {
        self.peek_next().is_some()
    }

    pub fn has_prev(&self) -> bool {
        self.peek_prev().is_some()
    }

    /// What to play when the current item ends: the same item when Repeat=One, nothing when
    /// auto-advance is off, otherwise [`Self::peek_next`].
    pub fn auto_advance_target(&self) -> Option<&PlaylistItem> {
        self.auto_advance_target_index()
            .map(|index| &self.items[index])
    }

    /// [`Self::auto_advance_target`] as an index into [`Self::items`] — unambiguous when the
    /// playlist repeats an entry, so a shell can load the item and then commit the cursor with
    /// [`Self::set_current_index`].
    pub fn auto_advance_target_index(&self) -> Option<usize> {
        self.auto_advance_matching(|_| true)
    }

    /// Preserve queue occurrences and the existing shuffle order. With Repeat All
    /// visit each candidate at most once, even if none is currently playable.
    pub fn auto_advance_matching(
        &self,
        mut playable: impl FnMut(&PlaylistItem) -> bool,
    ) -> Option<usize> {
        let current = self.current_index?;
        if self.repeat == RepeatMode::One {
            return playable(&self.items[current]).then_some(current);
        }
        if !self.auto_advance {
            return None;
        }
        let start = self.order.iter().position(|&i| i == current)? + 1;
        let wrap = if self.repeat == RepeatMode::All {
            start
        } else {
            0
        };
        self.order[start..]
            .iter()
            .chain(&self.order[..wrap])
            .copied()
            .find(|&i| playable(&self.items[i]))
    }

    /// An automatic step past unavailable rows is still sequential. A manual
    /// jump to that same index would reshuffle and replay the earlier rows.
    pub fn commit_auto_advance(&mut self, index: usize) {
        if let Some(current) = self.current_index
            && self.shuffle
            && self
                .order
                .iter()
                .skip_while(|&&i| i != current)
                .any(|&i| i == index)
        {
            self.current_index = Some(index);
        } else {
            self.set_current_index(index);
        }
    }

    /// Advance the cursor to the next item in play order and return it (`None` at the end).
    // Named for parity with the C# module; a playlist is not an iterator (prev, repeat, wrap).
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<PlaylistItem> {
        self.step(1)
    }

    pub fn prev(&mut self) -> Option<PlaylistItem> {
        self.step(-1)
    }

    fn step(&mut self, direction: isize) -> Option<PlaylistItem> {
        let index = self.neighbour(direction)?;
        self.set_current_index(index);
        Some(self.items[index].clone())
    }

    /// Move the cursor one step in play order, wrapping at both ends regardless of the repeat
    /// mode — the transport-button behavior (Repeat only governs what happens at end of file).
    /// `None` when there is nothing to move to (fewer than two items).
    pub fn step_wrapping(&mut self, direction: isize) -> Option<PlaylistItem> {
        let target = self.peek_wrapping_index(direction)?;
        self.set_current_index(target);
        Some(self.items[target].clone())
    }

    /// The [`Self::step_wrapping`] target as an index into [`Self::items`], without moving the
    /// cursor — a shell can attempt the load and commit the cursor only on success.
    pub fn peek_wrapping_index(&self, direction: isize) -> Option<usize> {
        if self.items.len() < 2 {
            return None;
        }

        let current = self.current_index.unwrap_or(0);
        let position = self.order.iter().position(|&index| index == current)? as isize;
        let len = self.order.len() as isize;
        Some(self.order[(position + direction).rem_euclid(len) as usize])
    }

    /// The next or previous playable item's index, without moving the cursor.
    /// When wrapping, visit each other occurrence at most once.
    pub fn playable_step_index(&self, direction: isize, wrap: bool) -> Option<usize> {
        if !matches!(direction, -1 | 1) {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let position = self.order.iter().position(|&index| index == current)? as isize;
        let len = self.order.len() as isize;
        for distance in 1..len {
            let candidate = position + direction * distance;
            if !wrap && !(0..len).contains(&candidate) {
                break;
            }
            let index = self.order[candidate.rem_euclid(len) as usize];
            let blocked = match self.items.get(index)? {
                PlaylistItem::Url(url) => crate::jellyfin::is_unavailable_playlist_stream(url),
                PlaylistItem::Local(_) => false,
            };
            if index != current && !blocked {
                return Some(index);
            }
        }
        None
    }

    /// Re-point the cursor at `item` if present. A sequential step keeps the order; jumping
    /// elsewhere while shuffled re-shuffles the remaining order (new current first) so a click
    /// never skips the items between, and a wrap reshuffles the next cycle.
    pub fn set_current(&mut self, item: &PlaylistItem) -> bool {
        let Some(index) = self.index_of(item) else {
            return false;
        };
        self.set_current_index(index)
    }

    /// [`Self::set_current`] addressed by index — what a click on the visible list means, and
    /// unambiguous when an M3U repeats an entry.
    pub fn set_current_index(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        if Some(index) == self.current_index {
            return true; // already current → no-op
        }

        if self.shuffle && self.current_index.is_some() {
            let old_position = self
                .order
                .iter()
                .position(|&order_index| Some(order_index) == self.current_index);
            let sequential = old_position.is_some_and(|position| {
                self.order.get(position + 1) == Some(&index)
                    || (position > 0 && self.order.get(position - 1) == Some(&index))
            });
            self.current_index = Some(index);
            if !sequential {
                self.rebuild_order();
            }
        } else {
            self.current_index = Some(index);
        }
        true
    }

    /// Adopt the playlist built for a newly loaded item, cursor on `current`. Identical items
    /// keep the current play order (a same-folder load is just a cursor move); new contents
    /// rebuild it.
    pub fn reset(&mut self, items: Vec<PlaylistItem>, current: &PlaylistItem) {
        self.labels.clear();
        if self.items == items {
            // The cursor may already sit on a later occurrence of `current` (set by index when
            // the playlist repeats an entry); re-finding by equality would snap it back to the
            // first duplicate and desync navigation from the visible position.
            if self.current() != Some(current) {
                self.set_current(current);
            }
            return;
        }

        self.items = items;
        self.current_index = self.index_of(current);
        self.rebuild_order();
    }

    /// Replace a playlist page at its current position, preserving repeats,
    /// surrounding items and anything queued while the page was being read.
    /// The first new entry becomes current even if it also occurs earlier.
    pub fn expand_current(&mut self, entries: Vec<PlaylistItem>) -> bool {
        let Some(index) = self.current_index else {
            return false;
        };
        if entries.is_empty() || !entries.iter().all(PlaylistItem::is_queueable) {
            return false;
        }
        if !self.labels.is_empty() {
            self.labels
                .splice(index..=index, std::iter::repeat_n(None, entries.len()));
        }
        self.items.splice(index..=index, entries);
        self.rebuild_order();
        true
    }

    /// Put `replacement` where `item` is, without moving the cursor or
    /// changing the play order.
    pub fn replace_item(&mut self, item: &PlaylistItem, replacement: PlaylistItem) -> bool {
        let Some(row) = self.items.iter_mut().find(|row| *row == item) else {
            return false;
        };
        *row = replacement;
        true
    }

    /// Drop all items (media closed). Play modes and the RNG state survive.
    pub fn clear(&mut self) {
        self.items.clear();
        self.labels.clear();
        self.order.clear();
        self.current_index = None;
    }

    /// Queue `additions` around the current media per `mode`, returning how many were queued, or
    /// `None` (playlist untouched) when nothing new would be added.
    ///
    /// `additions` may mix local files and stream URLs; both kinds follow the same rules. The
    /// playing item is never queued again, Append skips entries already in the playlist, and
    /// Play Next moves an entry already in the playlist to the slot after the current item.
    /// Entries match by exact item equality, so a URL matches only the identical URL string.
    ///
    /// `current_file` / `current_url` describe the loaded media (one or both may be `None`). A
    /// local current file not yet represented in the playlist is synthesized at the head so the
    /// queue always builds around the playing file, and the cursor lands on it; a stream URL is
    /// always inserted by the load path, so it is never synthesized here. This lets a
    /// single-URL / no-folder session grow a queue (PRD §2.6 short-queue state) — the URL stays
    /// current and the new items append after it.
    pub fn queue_insert(
        &mut self,
        current_file: Option<&Path>,
        current_url: Option<&str>,
        additions: Vec<PlaylistItem>,
        mode: QueueInsertMode,
    ) -> Option<usize> {
        let mut items = self.items.clone();
        // The session reports a playing URL without its start time (`#t=`, `?t=`), while the
        // queued entry keeps it; match the URL by identity so the cursor is not lost.
        let is_current = |item: &PlaylistItem| match item {
            PlaylistItem::Url(url) => current_url.is_some_and(|current| {
                current == url
                    || crate::url_start::url_identity(current)
                        == crate::url_start::url_identity(url)
            }),
            PlaylistItem::Local(_) => item.is_current(current_file, current_url),
        };
        // Keep the cursor on the occurrence it already points at: when the playlist repeats
        // the playing item, the first match is not necessarily the one playing.
        let mut cursor = self
            .current_index
            .filter(|&index| items.get(index).is_some_and(is_current));
        if let Some(current) = current_file {
            if items.is_empty() {
                items.push(PlaylistItem::Local(current.to_path_buf()));
            }
            if !items
                .iter()
                .any(|item| matches!(item, PlaylistItem::Local(path) if path.as_path() == current))
            {
                items.insert(0, PlaylistItem::Local(current.to_path_buf()));
                cursor = cursor.map(|index| index + 1);
            }
        }
        let mut selected = cursor.or_else(|| items.iter().position(is_current));

        let additions = additions
            .into_iter()
            .filter(|addition| !addition.is_current(current_file, current_url))
            .collect::<Vec<_>>();
        if additions.is_empty() {
            return None;
        }

        let mut shuffled = None;
        let count = match mode {
            QueueInsertMode::Append => {
                let additions = additions
                    .into_iter()
                    .filter(|addition| !items.contains(addition))
                    .collect::<Vec<_>>();
                if additions.is_empty() {
                    return None;
                }

                let count = additions.len();
                if self.shuffle && selected.is_some() && items.len() == self.items.len() {
                    // What has played does not come again: the additions go behind the rest,
                    // shuffled among themselves.
                    let mut added: Vec<usize> = (items.len()..items.len() + count).collect();
                    shuffle_items(&mut added, &mut self.shuffle_seed);
                    let mut order = self.order.clone();
                    order.extend(added);
                    shuffled = Some(order);
                }
                items.extend(additions);
                count
            }
            QueueInsertMode::PlayNext => {
                if let Some(index) = selected {
                    let moved = items[..index]
                        .iter()
                        .filter(|item| additions.contains(item))
                        .count();
                    selected = Some(index - moved);
                }
                if self.shuffle
                    && let Some(current) = selected
                    && items.len() == self.items.len()
                {
                    shuffled = Some(self.shuffled_after_insert(current, additions.len(), |i| {
                        additions.contains(&items[i])
                    }));
                }
                items.retain(|item| !additions.contains(item));
                let insertion = selected.map_or(items.len().min(1), |index| index + 1);
                let count = additions.len();
                items.splice(insertion..insertion, additions);
                count
            }
        };

        // Insertion by source preserves the relative order of occurrences
        // with the same identity. A new source has no saved label.
        if !self.labels.is_empty() {
            let mut by_source: HashMap<_, Vec<_>> = HashMap::new();
            for (item, label) in self.items.iter().zip(self.labels.drain(..)).rev() {
                by_source.entry(item).or_default().push(label);
            }
            self.labels.extend(
                items
                    .iter()
                    .map(|item| by_source.get_mut(item).and_then(Vec::pop).flatten()),
            );
        }
        self.current_index = selected;
        self.items = items;
        if let Some(order) = shuffled {
            self.order = order;
        } else {
            self.rebuild_order();
        }
        Some(count)
    }

    /// What is still to play after the current item, in the order that it plays. Repeat All does not
    /// begin the list anew here.
    pub fn upcoming(&self) -> Vec<&PlaylistItem> {
        let rows = self.upcoming_indexes().iter();
        rows.filter_map(|&index| self.items.get(index)).collect()
    }

    /// Where [`Self::upcoming`] stand.
    pub fn upcoming_indexes(&self) -> &[usize] {
        let at = self
            .order
            .iter()
            .position(|&index| Some(index) == self.current_index);
        at.map_or(&[][..], |at| &self.order[at + 1..])
    }

    /// Take out the current row, which does not play. The next one in play order takes its place, or
    /// the first one when it was the last. The others keep their order, also with Shuffle.
    pub fn remove_current(&mut self) -> bool {
        let Some(current) = self.current_index else {
            return false;
        };
        let at = self.order.iter().position(|&index| index == current);
        self.items.remove(current);
        if !self.labels.is_empty() {
            self.labels.remove(current);
        }
        self.order.retain(|&index| index != current);
        for index in &mut self.order {
            *index -= usize::from(*index > current);
        }
        let next = at.and_then(|at| self.order.get(at));
        self.current_index = next.or(self.order.first()).copied();
        true
    }

    /// Move the item at `from` so it sits at `to` (positions after the removal), keeping the
    /// cursor on the item it was on. `false` for out-of-range or no-op moves.
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from >= self.items.len() || from == to {
            return false;
        }

        let target = to.min(self.items.len() - 1);
        self.move_row(from, target);
        self.current_index = self.current_index.map(|current| {
            if current == from {
                return target;
            }
            let current = if current > from { current - 1 } else { current };
            if current >= target {
                current + 1
            } else {
                current
            }
        });
        if self.shuffle {
            // A drag is about one row. What plays when stays, also a request of Play Next.
            let moved = |index: usize| {
                if index == from {
                    return target;
                }
                let index = index - usize::from(index > from);
                index + usize::from(index >= target)
            };
            self.order.iter_mut().for_each(|it| *it = moved(*it));
        } else {
            self.rebuild_order();
        }
        true
    }

    /// Point at a row that nothing led to, as after the file in front has left. The play order stays.
    pub fn point_at(&mut self, index: usize) -> bool {
        let there = index < self.items.len();
        if there {
            self.current_index = Some(index);
        }
        there
    }

    fn move_row(&mut self, from: usize, to: usize) {
        let item = self.items.remove(from);
        self.items.insert(to, item);
        if !self.labels.is_empty() {
            let label = self.labels.remove(from);
            self.labels.insert(to, label);
        }
    }

    /// Translate old occurrence indices to the edited rows, keeping earlier
    /// Play Next requests and the traversal on either side of the cursor.
    fn shuffled_after_insert(
        &self,
        current: usize,
        count: usize,
        moved: impl Fn(usize) -> bool,
    ) -> Vec<usize> {
        let mut next = 0;
        let mut indices = Vec::with_capacity(self.len());
        for old in 0..self.len() {
            if moved(old) {
                indices.push(None);
            } else {
                indices.push(Some(if next > current { next + count } else { next }));
                next += 1;
            }
        }
        let mut order = Vec::with_capacity(next + count);
        for &old in &self.order {
            if let Some(index) = indices[old] {
                order.push(index);
                if index == current {
                    order.extend(current + 1..=current + count);
                }
            }
        }
        order
    }

    /// Move an existing queued item directly after the current one.
    pub fn play_next(&mut self, index: usize) -> bool {
        let Some(current) = self.current_index else {
            return false;
        };
        if index >= self.items.len() || index == current {
            return false;
        }
        if index == current + 1 && (!self.shuffle || self.peek_wrapping_index(1) == Some(index)) {
            return false;
        }

        let target = if index < current {
            current
        } else {
            current + 1
        };
        if self.shuffle {
            self.order = self.shuffled_after_insert(target - 1, 1, |old| old == index);
            self.move_row(index, target);
            self.current_index = Some(target - 1);
            true
        } else {
            self.reorder(index, target)
        }
    }

    /// Remove the item at `index`. Refuses to remove the playing item or the last one left.
    pub fn remove(&mut self, index: usize) -> bool {
        if self.items.len() <= 1 || index >= self.items.len() {
            return false;
        }
        if Some(index) == self.current_index {
            return false;
        }

        self.items.remove(index);
        if !self.labels.is_empty() {
            self.labels.remove(index);
        }
        self.current_index = self.current_index.map(|current| {
            if current > index {
                current - 1
            } else {
                current
            }
        });
        // The rest keeps its order, also with Shuffle.
        self.order.retain(|&it| it != index);
        for it in &mut self.order {
            *it -= usize::from(*it > index);
        }
        true
    }

    /// Retire a source that is no longer available, retaining every other queued item.
    /// Unlike a queue edit, this may remove the playing source after the shell unloads it.
    pub fn remove_unavailable_source(&mut self, source: &PlaylistItem) -> usize {
        self.remove_unavailable_matching(|item| item == source)
    }

    /// Retire a batch of unavailable items while keeping the cursor and labels aligned.
    pub fn remove_unavailable_matching(
        &mut self,
        unavailable: impl Fn(&PlaylistItem) -> bool,
    ) -> usize {
        let keep = self.items.iter().map(|item| !unavailable(item)).collect();
        self.keep_rows(keep)
    }

    /// Leave the rows that `keep` says. Returns how many went.
    fn keep_rows(&mut self, keep: Vec<bool>) -> usize {
        let before = self.items.len();
        let mut place = 0;
        let places: Vec<_> = keep
            .iter()
            .map(|&present| {
                place += usize::from(present);
                present.then(|| place - 1)
            })
            .collect();
        self.current_index = self.current_index.and_then(|index| places[index]);
        let mut rows = keep.iter();
        self.labels.retain(|_| rows.next() != Some(&false));
        let mut rows = keep.into_iter();
        self.items.retain(|_| rows.next().unwrap_or(true));
        if self.items.len() != before {
            // The rest keeps its order: a new one would play again what was heard.
            let order = std::mem::take(&mut self.order).into_iter();
            self.order = order.filter_map(|index| places[index]).collect();
        }
        before - self.items.len()
    }

    /// Take the rows that `gone` names out, the current one among them or not. The rest keeps its
    /// order. When the current row goes, the cursor moves to the next row in play order that is
    /// `playable`, or from the end to the first of them. Returns that move.
    pub fn withdraw_matching(
        &mut self,
        gone: impl Fn(&PlaylistItem) -> bool,
        playable: impl Fn(&PlaylistItem) -> bool,
    ) -> Option<Follower> {
        // Once for each row: the answer can change meanwhile.
        let keep: Vec<_> = self.items.iter().map(|item| !gone(item)).collect();
        let at = self.current_index.filter(|&at| !keep[at]);
        let at = at.and_then(|at| self.order.iter().position(|&index| index == at));
        let next = at.and_then(|at| {
            let after = self.order[at..].iter().map(|&index| (index, false));
            let before = self.order[..at].iter().map(|&index| (index, true));
            let mut rows = after.chain(before);
            rows.find(|&(index, _)| keep[index] && playable(&self.items[index]))
        });
        let next = next.map(|(index, wraps)| Follower {
            index: keep[..index].iter().filter(|&&stays| stays).count(),
            wraps,
        });
        self.keep_rows(keep);
        if let Some(next) = next {
            self.current_index = Some(next.index);
        }
        next
    }

    /// Remove every queued item except the playing item.
    pub fn clear_queue(&mut self) -> bool {
        if self.items.len() <= 1 {
            return false;
        }
        let Some(current) = self.current().cloned() else {
            return false;
        };

        if let Some(index) = self.current_index
            && !self.labels.is_empty()
        {
            self.labels.swap(0, index);
            self.labels.truncate(1);
        }
        self.items.clear();
        self.items.push(current);
        self.current_index = Some(0);
        self.rebuild_order();
        true
    }

    /// Map a drop before/after a visible row to the destination index expected by [`Self::reorder`].
    pub fn drop_target_index(
        source_index: usize,
        row_index: usize,
        drop_after: bool,
    ) -> Option<usize> {
        if source_index == row_index {
            return None;
        }

        let target = match (drop_after, source_index < row_index) {
            (false, true) => row_index.saturating_sub(1),
            (false, false) => row_index,
            (true, true) => row_index,
            (true, false) => row_index + 1,
        };
        (target != source_index).then_some(target)
    }

    fn neighbour(&self, step: isize) -> Option<usize> {
        let current = self.current_index?;
        if self.order.is_empty() {
            return None;
        }

        let position = self.order.iter().position(|&index| index == current)? as isize + step;
        let len = self.order.len() as isize;
        let position = if position < 0 || position >= len {
            if self.repeat != RepeatMode::All {
                return None;
            }
            position.rem_euclid(len) // wrap
        } else {
            position
        };
        Some(self.order[position as usize])
    }

    fn rebuild_order(&mut self) {
        self.order = (0..self.items.len()).collect();
        if !self.shuffle {
            return;
        }

        shuffle_items(&mut self.order, &mut self.shuffle_seed);
        if let Some(current) = self.current_index {
            // Keep the playing item at the front so it isn't skipped.
            self.order.retain(|&index| index != current);
            self.order.insert(0, current);
        }
    }

    fn index_of(&self, item: &PlaylistItem) -> Option<usize> {
        self.items.iter().position(|existing| existing == item)
    }
}

/// Fisher–Yates order for either a playlist or a one-off shuffled album.
pub fn shuffle_items<T>(items: &mut [T], seed: &mut u64) {
    for index in (1..items.len()).rev() {
        let swap_with = (next_shuffle_value(seed) as usize) % (index + 1);
        items.swap(index, swap_with);
    }
}

// xorshift64: deterministic given the seed, never yields zero (a zero seed is bumped to one).
fn next_shuffle_value(seed: &mut u64) -> u64 {
    let mut value = (*seed).max(1);
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *seed = value;
    value
}

/// Prefix of the History key of a local path that is not valid UTF-8 (#1056).
#[cfg(unix)]
const ENCODED_PATH_KEY_PREFIX: &str = "file://";

/// How History shows `key`: the key itself, or, for a path that is not valid UTF-8, the
/// path's display string.
#[must_use]
pub fn history_key_display(key: &str) -> Cow<'_, str> {
    match decode_path_key(key) {
        Some(path) => Cow::Owned(path.to_string_lossy().into_owned()),
        None => Cow::Borrowed(key),
    }
}

fn local_history_key(path: &Path) -> String {
    match path.to_str() {
        Some(text) => text.to_owned(),
        None => encode_path_key(path),
    }
}

#[cfg(unix)]
fn encode_path_key(path: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::unix::ffi::OsStrExt;

    let mut key = String::from(ENCODED_PATH_KEY_PREFIX);
    for chunk in path.as_os_str().as_bytes().utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch == '%' {
                key.push_str("%25");
            } else {
                key.push(ch);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(key, "%{byte:02X}");
        }
    }
    key
}

#[cfg(not(unix))]
fn encode_path_key(path: &Path) -> String {
    // Only Unix paths carry bytes that are not UTF-8.
    path.to_string_lossy().into_owned()
}

/// The path an [`encode_path_key`] key names. `None` for every other key, including a
/// `file://` text this encoder would not have written.
#[cfg(unix)]
fn decode_path_key(key: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let encoded = key.strip_prefix(ENCODED_PATH_KEY_PREFIX)?.as_bytes();
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut index = 0;
    while index < encoded.len() {
        if encoded[index] == b'%' {
            let hex = std::str::from_utf8(encoded.get(index + 1..index + 3)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            bytes.push(encoded[index]);
            index += 1;
        }
    }
    if std::str::from_utf8(&bytes).is_ok() {
        return None;
    }
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(&bytes));
    (encode_path_key(&path) == key).then_some(path)
}

#[cfg(not(unix))]
fn decode_path_key(_key: &str) -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn history_identity_round_trips_original_url_without_normalization() {
        let url = "https://example.com/watch?v=stable-id&token=required%2Fvalue#chapter";
        let source = PlaylistItem::from_history_key(url);

        assert_eq!(source, PlaylistItem::Url(url.to_owned()));
        assert_eq!(source.history_key(), url);

        let local = PlaylistItem::from_history_key("/media/archive/movie.mkv");
        assert_eq!(
            local,
            PlaylistItem::Local(PathBuf::from("/media/archive/movie.mkv"))
        );
        assert_eq!(local.history_key(), "/media/archive/movie.mkv");
    }

    /// #1056: a path that is not UTF-8 is keyed exactly and readably; a UTF-8 path keeps
    /// the key History has always written for it.
    #[cfg(unix)]
    #[test]
    fn history_key_keeps_the_exact_bytes_of_a_path_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;

        let raw: &[u8] = b"/media/caf\xe9/100% song\xff.flac";
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(raw));
        let source = PlaylistItem::Local(path.clone());
        let key = source.history_key();
        assert_eq!(key, "file:///media/caf%E9/100%25 song%FF.flac");
        assert_eq!(PlaylistItem::from_history_key(&key), source);
        assert_eq!(
            history_key_display(&key),
            "/media/caf\u{fffd}/100% song\u{fffd}.flac"
        );

        // Names that differ only in such bytes keep apart.
        let other = PathBuf::from(std::ffi::OsStr::from_bytes(
            b"/media/caf\xe8/100% song\xff.flac",
        ));
        assert_ne!(PlaylistItem::Local(other).history_key(), key);

        // UTF-8 paths, `%` included, keep their plain keys.
        let plain = local("/media/Песни/100% track.flac");
        assert_eq!(plain.history_key(), "/media/Песни/100% track.flac");
        assert_eq!(
            history_key_display("/media/Песни/100% track.flac"),
            "/media/Песни/100% track.flac"
        );

        // Only a key this encoder writes names such a path; other `file://` text reads as before.
        for written in [
            "file:///media/movie.mkv",
            "file:///media/caf%e9.mkv",
            "file:///media/caf%E",
        ] {
            assert_eq!(
                PlaylistItem::from_history_key(written),
                PlaylistItem::Local(PathBuf::from(written)),
                "{written}"
            );
        }
    }

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    fn url(url: &str) -> PlaylistItem {
        PlaylistItem::Url(url.to_owned())
    }

    // Intentionally unsorted input, as in the C# suite.
    fn folder() -> Vec<PlaylistItem> {
        vec![
            local(r"C:\v\ep10.mkv"),
            local(r"C:\v\ep1.mkv"),
            local(r"C:\v\ep2.mkv"),
        ]
    }

    /// Eight files, so that a shuffled order cannot be the natural one by luck.
    fn season() -> Vec<PlaylistItem> {
        (1..=8).map(|n| local(&format!("/v/ep{n}.mkv"))).collect()
    }

    /// The playing item and everything played after it.
    fn play_to_the_end(playlist: &mut Playlist) -> Vec<PlaylistItem> {
        let mut played = vec![playlist.current().cloned().expect("a playing item")];
        while let Some(next) = playlist.next() {
            played.push(next);
        }
        played
    }

    fn folder_playlist(current: &str) -> Playlist {
        Playlist::from_items(folder(), Some(&local(current)), true)
    }

    #[test]
    fn construct_sorts_and_lands_on_current() {
        let playlist = folder_playlist(r"C:\v\ep2.mkv");

        assert_eq!(playlist.len(), 3);
        assert_eq!(
            playlist.items(),
            [
                local(r"C:\v\ep1.mkv"),
                local(r"C:\v\ep2.mkv"),
                local(r"C:\v\ep10.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(1));
        assert_eq!(playlist.current(), Some(&local(r"C:\v\ep2.mkv")));
    }

    #[test]
    fn next_prev_walk_the_list() {
        let mut playlist = folder_playlist(r"C:\v\ep1.mkv");

        assert!(playlist.has_next());
        assert!(!playlist.has_prev());
        assert_eq!(playlist.next(), Some(local(r"C:\v\ep2.mkv")));
        assert_eq!(playlist.next(), Some(local(r"C:\v\ep10.mkv")));
        assert!(!playlist.has_next());
        assert_eq!(playlist.next(), None); // at the end
        assert_eq!(playlist.prev(), Some(local(r"C:\v\ep2.mkv")));
        assert_eq!(playlist.prev(), Some(local(r"C:\v\ep1.mkv")));
        assert_eq!(playlist.prev(), None); // at the start
    }

    #[test]
    fn current_not_in_folder_has_no_neighbours() {
        let playlist = folder_playlist(r"C:\other\x.mkv");

        assert_eq!(playlist.current_index(), None);
        assert!(!playlist.has_next());
        assert!(!playlist.has_prev());
        assert_eq!(playlist.current(), None);
    }

    #[test]
    fn set_current_repoints_when_present_and_ignores_misses() {
        let mut playlist = folder_playlist(r"C:\v\ep1.mkv");

        assert!(playlist.set_current(&local(r"C:\v\ep10.mkv")));
        assert_eq!(playlist.current(), Some(&local(r"C:\v\ep10.mkv")));
        assert!(!playlist.set_current(&local(r"C:\v\missing.mkv")));
        assert_eq!(playlist.current(), Some(&local(r"C:\v\ep10.mkv"))); // unchanged on miss
    }

    #[test]
    fn peek_returns_neighbours_without_moving_cursor() {
        let mut playlist = folder_playlist(r"C:\v\ep1.mkv");

        assert_eq!(playlist.peek_next(), Some(&local(r"C:\v\ep2.mkv")));
        assert_eq!(playlist.peek_prev(), None); // at the start
        assert_eq!(playlist.current_index(), Some(0)); // peeking did not move the cursor

        playlist.set_current(&local(r"C:\v\ep10.mkv")); // last item
        assert_eq!(playlist.peek_next(), None);
        assert_eq!(playlist.peek_prev(), Some(&local(r"C:\v\ep2.mkv")));
        assert_eq!(playlist.current_index(), Some(2));
    }

    #[test]
    fn repeat_off_stops_at_end() {
        let playlist = folder_playlist(r"C:\v\ep10.mkv"); // last item, Repeat=Off (default)

        assert_eq!(playlist.peek_next(), None);
        assert_eq!(playlist.auto_advance_target(), None);
    }

    #[test]
    fn repeat_all_wraps_at_both_ends() {
        let mut last = folder_playlist(r"C:\v\ep10.mkv");
        last.set_repeat(RepeatMode::All);
        assert_eq!(last.peek_next(), Some(&local(r"C:\v\ep1.mkv"))); // end → first

        let mut first = folder_playlist(r"C:\v\ep1.mkv");
        first.set_repeat(RepeatMode::All);
        assert_eq!(first.peek_prev(), Some(&local(r"C:\v\ep10.mkv"))); // start → last
    }

    #[test]
    fn repeat_one_replays_on_auto_advance_but_manual_next_still_moves() {
        let mut playlist = folder_playlist(r"C:\v\ep2.mkv");
        playlist.set_repeat(RepeatMode::One);

        // EOF replays the current item.
        assert_eq!(
            playlist.auto_advance_target(),
            Some(&local(r"C:\v\ep2.mkv"))
        );
        // A manual hop still advances.
        assert_eq!(playlist.peek_next(), Some(&local(r"C:\v\ep10.mkv")));
    }

    #[test]
    fn shuffle_visits_every_file_once_starting_from_current() {
        let season = season();
        for current in &season {
            let mut playlist = Playlist::from_items(season.clone(), Some(current), false);
            playlist.set_shuffle(true);

            // Repeat is off, so a file placed before the playing one would never be played.
            let played = play_to_the_end(&mut playlist);

            assert_eq!(&played[0], current); // the playing item stays first
            assert_eq!(played.len(), season.len());
            assert_eq!(played.iter().collect::<HashSet<_>>().len(), season.len());
            let mut others = season.clone();
            others.retain(|item| item != current);
            assert_ne!(played[1..], others, "the others are shuffled");
        }
    }

    #[test]
    fn shuffle_off_restores_natural_order() {
        let season = season();
        let mut playlist = Playlist::from_items(season.clone(), Some(&season[0]), false);

        playlist.set_shuffle(true);
        assert_ne!(playlist.shuffled_order().unwrap(), [0, 1, 2, 3, 4, 5, 6, 7]);
        playlist.set_shuffle(false);

        assert_eq!(play_to_the_end(&mut playlist), season);
    }

    #[test]
    fn shuffle_direct_jump_strands_no_file_under_repeat_off() {
        let items = (1..=6)
            .map(|n| local(&format!(r"C:\v\{n}.mkv")))
            .collect::<Vec<_>>();
        let mut playlist = Playlist::from_items(items.clone(), Some(&items[0]), true);
        playlist.reseed(3);
        playlist.set_shuffle(true);

        // A direct jump (clicking an Up-Next row), not a sequential step.
        playlist.set_current(&items[5]);
        let mut seen = HashSet::new();
        seen.insert(playlist.current().cloned().expect("current should be set"));
        while let Some(next) = playlist.next() {
            seen.insert(next); // Repeat=Off — walk to the end of the cycle
        }

        // The jump re-shuffled, so nothing is stranded this cycle.
        assert_eq!(seen.len(), items.len());
    }

    // ---- Absorbed Linux shell engine (queue / reorder / remove / transport wrap) ----

    #[test]
    fn the_row_in_front_goes_and_the_others_keep_their_order() {
        let rows = |list: &Playlist| -> Vec<String> {
            let rows = list.current().into_iter().chain(list.upcoming());
            rows.map(PlaylistItem::display_name).collect()
        };
        for shuffle in [false, true] {
            let mut list = folder_playlist(r"C:\v\ep2.mkv");
            list.set_shuffle(shuffle);
            let before = rows(&list);
            for left in 1..before.len() {
                assert!(list.remove_current());
                assert_eq!(rows(&list), before[left..], "shuffle: {shuffle}");
            }
            // What was before it in the list is all that is left.
            while !list.is_empty() {
                assert!(list.current().is_some() && list.remove_current());
            }
            assert!(!list.remove_current() && list.current().is_none());
        }
    }

    #[test]
    fn queue_append_adds_new_media_to_the_end() {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/current.mkv"),
                url("https://example.test/stream"),
                local("/media/queued.mkv"),
            ],
            Some(&local("/media/current.mkv")),
            false,
        );
        let additions = vec![
            local("/media/current.mkv"),
            local("/media/queued.mkv"),
            local("/media/new.mp4"),
            local("/media/album.flac"),
        ];

        let count = playlist
            .queue_insert(
                Some(Path::new("/media/current.mkv")),
                None,
                additions,
                QueueInsertMode::Append,
            )
            .expect("new media should append");

        assert_eq!(count, 2);
        assert_eq!(
            playlist.items(),
            [
                local("/media/current.mkv"),
                url("https://example.test/stream"),
                local("/media/queued.mkv"),
                local("/media/new.mp4"),
                local("/media/album.flac"),
            ]
        );
        assert_eq!(playlist.current(), Some(&local("/media/current.mkv")));
    }

    #[test]
    fn queue_play_next_inserts_after_current_and_moves_existing_items() {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/previous.mkv"),
                local("/media/current.mkv"),
                url("https://example.test/stream"),
                local("/media/later.mkv"),
                local("/media/final.mkv"),
            ],
            Some(&local("/media/current.mkv")),
            false,
        );
        let additions = vec![local("/media/later.mkv"), local("/media/new.mp4")];

        let count = playlist
            .queue_insert(
                Some(Path::new("/media/current.mkv")),
                None,
                additions,
                QueueInsertMode::PlayNext,
            )
            .expect("play next should insert");

        assert_eq!(count, 2);
        assert_eq!(
            playlist.items(),
            [
                local("/media/previous.mkv"),
                local("/media/current.mkv"),
                local("/media/later.mkv"),
                local("/media/new.mp4"),
                url("https://example.test/stream"),
                local("/media/final.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(1));
    }

    #[test]
    fn queue_rejects_current_only_selection() {
        let mut playlist = Playlist::from_items(
            vec![local("/media/current.mkv")],
            Some(&local("/media/current.mkv")),
            false,
        );

        assert_eq!(
            playlist.queue_insert(
                Some(Path::new("/media/current.mkv")),
                None,
                vec![local("/media/current.mkv")],
                QueueInsertMode::Append,
            ),
            None
        );
        assert_eq!(playlist.items(), [local("/media/current.mkv")]);
    }

    #[test]
    fn queue_append_grows_a_single_url_short_queue() {
        // PRD §2.6 short-queue state: one stream URL, no local file. The queue
        // must still grow — the URL stays current and the new local files append
        // after it — so the shell's "Add files to queue" affordance works for
        // the single-URL session it is shown in.
        let stream = "https://stream.example/live/channel-one.m3u8";
        let current = url(stream);
        let mut playlist = Playlist::from_items(vec![current.clone()], Some(&current), false);

        let count = playlist
            .queue_insert(
                None,
                Some(stream),
                vec![local("/media/queued-a.mkv"), local("/media/queued-b.mp4")],
                QueueInsertMode::Append,
            )
            .expect("url short queue should grow");

        assert_eq!(count, 2);
        assert_eq!(
            playlist.items(),
            [
                url(stream),
                local("/media/queued-a.mkv"),
                local("/media/queued-b.mp4")
            ]
        );
        assert_eq!(playlist.current(), Some(&url(stream)));
        assert_eq!(playlist.current_index(), Some(0));
    }

    #[test]
    fn queue_play_next_inserts_after_a_single_url_current() {
        let stream = "https://stream.example/live/channel-one.m3u8";
        let current = url(stream);
        let mut playlist = Playlist::from_items(vec![current.clone()], Some(&current), false);

        let count = playlist
            .queue_insert(
                None,
                Some(stream),
                vec![local("/media/play-next.mkv")],
                QueueInsertMode::PlayNext,
            )
            .expect("play next should insert after the url");

        assert_eq!(count, 1);
        assert_eq!(
            playlist.items(),
            [url(stream), local("/media/play-next.mkv")]
        );
        assert_eq!(playlist.current(), Some(&url(stream)));
        assert_eq!(playlist.current_index(), Some(0));
    }

    #[test]
    fn queue_append_rejects_when_additions_already_queued_for_url_current() {
        let stream = "https://stream.example/live/channel-one.m3u8";
        let current = url(stream);
        let mut playlist = Playlist::from_items(
            vec![current.clone(), local("/media/queued.mkv")],
            Some(&current),
            false,
        );

        assert_eq!(
            playlist.queue_insert(
                None,
                Some(stream),
                vec![local("/media/queued.mkv")],
                QueueInsertMode::Append,
            ),
            None
        );
        assert_eq!(playlist.items(), [url(stream), local("/media/queued.mkv")]);
    }

    #[test]
    fn queue_append_adds_urls_after_local_current_and_skips_queued_entries() {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/current.mkv"),
                url("https://clips.example/C0001.MP4"),
                local("/media/queued.mkv"),
            ],
            Some(&local("/media/current.mkv")),
            false,
        );

        let count = playlist
            .queue_insert(
                Some(Path::new("/media/current.mkv")),
                None,
                vec![
                    url("https://clips.example/C0001.MP4"),
                    url("https://clips.example/C0002.MOV"),
                    local("/media/queued.mkv"),
                    local("/media/new.mp4"),
                    // A different query is a different URL; entries match by exact string.
                    url("https://clips.example/C0001.MP4?range=full"),
                ],
                QueueInsertMode::Append,
            )
            .expect("new urls and files should append");

        assert_eq!(count, 3);
        assert_eq!(
            playlist.items(),
            [
                local("/media/current.mkv"),
                url("https://clips.example/C0001.MP4"),
                local("/media/queued.mkv"),
                url("https://clips.example/C0002.MOV"),
                local("/media/new.mp4"),
                url("https://clips.example/C0001.MP4?range=full"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(0));
        assert_eq!(
            playlist.peek_next(),
            Some(&url("https://clips.example/C0001.MP4"))
        );
    }

    #[test]
    fn queue_append_keeps_the_shuffled_order() {
        let files = ["a", "b", "c", "d", "e", "f"].map(|name| local(&format!("/media/{name}.mkv")));
        let mut playlist = Playlist::from_items(files.to_vec(), Some(&files[0]), false);
        playlist.set_shuffle(true);
        let next = playlist.peek_next().cloned().unwrap();
        assert!(playlist.set_current(&next));
        let mut order = playlist.shuffled_order().unwrap().to_vec();

        let PlaylistItem::Local(playing) = &next else {
            unreachable!()
        };
        let added = local("/media/new.mkv");
        assert_eq!(
            playlist.queue_insert(
                Some(playing.as_path()),
                None,
                vec![added],
                QueueInsertMode::Append
            ),
            Some(1)
        );
        order.push(6);
        assert_eq!(playlist.shuffled_order(), Some(order.as_slice()));

        // Several at once are shuffled among themselves.
        let album = (0..30).map(|track| local(&format!("/media/{track}.flac")));
        let count = playlist.queue_insert(
            Some(playing.as_path()),
            None,
            album.collect(),
            QueueInsertMode::Append,
        );
        assert_eq!(count, Some(30));
        let shuffled = playlist.shuffled_order().unwrap();
        assert_eq!(shuffled[..7], order);
        let mut added = shuffled[7..].to_vec();
        assert!(!added.is_sorted(), "{added:?}");
        added.sort_unstable();
        assert_eq!(added, (7..37).collect::<Vec<_>>());
    }

    #[test]
    fn queue_play_next_moves_a_queued_url_and_inserts_new_urls_after_current() {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/previous.mkv"),
                local("/media/current.mkv"),
                local("/media/later.mkv"),
                url("https://clips.example/C0001.MP4"),
            ],
            Some(&local("/media/current.mkv")),
            false,
        );

        let count = playlist
            .queue_insert(
                Some(Path::new("/media/current.mkv")),
                None,
                vec![
                    url("https://clips.example/C0001.MP4"),
                    url("https://clips.example/C0002.MOV"),
                ],
                QueueInsertMode::PlayNext,
            )
            .expect("play next should insert urls");

        assert_eq!(count, 2);
        assert_eq!(
            playlist.items(),
            [
                local("/media/previous.mkv"),
                local("/media/current.mkv"),
                url("https://clips.example/C0001.MP4"),
                url("https://clips.example/C0002.MOV"),
                local("/media/later.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(1));
        assert_eq!(
            playlist.auto_advance_target(),
            Some(&url("https://clips.example/C0001.MP4"))
        );
    }

    #[test]
    fn queue_never_requeues_the_playing_url_in_either_mode() {
        let stream = "https://clips.example/C0001.MP4";
        let current = url(stream);
        for mode in [QueueInsertMode::Append, QueueInsertMode::PlayNext] {
            let mut playlist = Playlist::from_items(
                vec![current.clone(), local("/media/queued.mkv")],
                Some(&current),
                false,
            );

            assert_eq!(
                playlist.queue_insert(None, Some(stream), vec![url(stream)], mode),
                None,
                "{mode:?} must not queue the playing url again"
            );
            assert_eq!(playlist.items(), [url(stream), local("/media/queued.mkv")]);
            assert_eq!(playlist.current_index(), Some(0));
        }
    }

    #[test]
    fn queue_play_next_after_a_url_current_mixes_urls_and_files() {
        let stream = "https://clips.example/C0001.MP4";
        let current = url(stream);
        let mut playlist = Playlist::from_items(
            vec![
                current.clone(),
                local("/media/queued.mkv"),
                url("https://clips.example/C0003.MP4"),
            ],
            Some(&current),
            false,
        );

        let count = playlist
            .queue_insert(
                None,
                Some(stream),
                vec![
                    url(stream),
                    url("https://clips.example/C0003.MP4"),
                    local("/media/next.mkv"),
                ],
                QueueInsertMode::PlayNext,
            )
            .expect("play next should insert after the url");

        assert_eq!(count, 2);
        assert_eq!(
            playlist.items(),
            [
                url(stream),
                url("https://clips.example/C0003.MP4"),
                local("/media/next.mkv"),
                local("/media/queued.mkv"),
            ]
        );
        assert_eq!(playlist.current(), Some(&url(stream)));
    }

    #[test]
    fn queue_url_into_a_local_session_synthesizes_the_playing_file_first() {
        // A single local file opened without a folder playlist: the queue builds around it.
        let mut playlist = Playlist::default();

        let count = playlist
            .queue_insert(
                Some(Path::new("/media/current.mkv")),
                None,
                vec![url("https://clips.example/C0001.MP4")],
                QueueInsertMode::Append,
            )
            .expect("url should queue after the playing file");

        assert_eq!(count, 1);
        assert_eq!(
            playlist.items(),
            [
                local("/media/current.mkv"),
                url("https://clips.example/C0001.MP4"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(0));
    }

    /// #1310: a saved copy `[A, B, A, C]` playing its second `A` (index 2).
    fn saved_copy_on_second_occurrence(a: &PlaylistItem) -> Playlist {
        let (b, c) = match a {
            PlaylistItem::Local(_) => (local("/m/b.mkv"), local("/m/c.mkv")),
            PlaylistItem::Url(_) => (
                url("https://example.test/b.mp4"),
                url("https://example.test/c.mp4"),
            ),
        };
        let mut playlist = Playlist::from_items(vec![a.clone(), b, a.clone(), c], Some(a), false);
        assert!(playlist.set_current_index(2));
        playlist
    }

    /// Play Next, Append, and a move of `B` across the cursor keep the playing
    /// occurrence of `a`; `playing` is what the session reports as loaded.
    fn assert_saved_copy_keeps_the_second_occurrence(
        a: PlaylistItem,
        playing: (Option<&Path>, Option<&str>),
        x: PlaylistItem,
        y: PlaylistItem,
    ) {
        let (file, stream) = playing;
        let mut playlist = saved_copy_on_second_occurrence(&a);
        let b = playlist.items()[1].clone();
        let c = playlist.items()[3].clone();

        assert_eq!(
            playlist.queue_insert(file, stream, vec![x.clone()], QueueInsertMode::PlayNext),
            Some(1)
        );
        assert_eq!(
            playlist.items(),
            [a.clone(), b.clone(), a.clone(), x.clone(), c.clone()]
        );
        assert_eq!(playlist.current_index(), Some(2), "Play Next keeps row 3");
        assert_eq!(playlist.peek_next(), Some(&x));

        assert_eq!(
            playlist.queue_insert(file, stream, vec![y.clone()], QueueInsertMode::Append),
            Some(1)
        );
        assert_eq!(
            playlist.items(),
            [
                a.clone(),
                b.clone(),
                a.clone(),
                x.clone(),
                c.clone(),
                y.clone()
            ]
        );
        assert_eq!(playlist.current_index(), Some(2), "Append keeps row 3");

        // `B` moves past the cursor: the index drops by one, the same `A` plays.
        assert!(playlist.reorder(1, 3));
        assert_eq!(
            playlist.items(),
            [
                a.clone(),
                a.clone(),
                x.clone(),
                b.clone(),
                c.clone(),
                y.clone()
            ]
        );
        assert_eq!(playlist.current_index(), Some(1));
        assert_eq!(playlist.peek_next(), Some(&x), "still the second A");

        // And back before it: the index rises again.
        assert!(playlist.reorder(3, 0));
        assert_eq!(playlist.items(), [b, a.clone(), a, x.clone(), c, y]);
        assert_eq!(playlist.current_index(), Some(2));
        assert_eq!(playlist.peek_next(), Some(&x), "still the second A");
    }

    #[test]
    fn saved_copy_keeps_a_repeated_local_occurrence_through_queue_edits() {
        assert_saved_copy_keeps_the_second_occurrence(
            local("/m/a.mkv"),
            (Some(Path::new("/m/a.mkv")), None),
            local("/new/x.mkv"),
            local("/new/y.mkv"),
        );
    }

    #[test]
    fn saved_copy_keeps_a_repeated_url_occurrence_through_queue_edits() {
        assert_saved_copy_keeps_the_second_occurrence(
            url("https://example.test/a.mp4"),
            (None, Some("https://example.test/a.mp4")),
            url("https://example.test/x.mp4"),
            url("https://example.test/y.mp4"),
        );
    }

    /// The session reports a playing URL without its start time; the saved entry keeps it.
    #[test]
    fn saved_copy_keeps_a_repeated_url_occurrence_with_a_start_time_through_queue_edits() {
        assert_saved_copy_keeps_the_second_occurrence(
            url("https://example.test/a.mp4#t=30"),
            (None, Some("https://example.test/a.mp4")),
            url("https://example.test/x.mp4"),
            url("https://example.test/y.mp4"),
        );
        assert_saved_copy_keeps_the_second_occurrence(
            url("https://www.youtube.com/watch?v=aaaaaaaaaaa&t=30"),
            (None, Some("https://www.youtube.com/watch?v=aaaaaaaaaaa")),
            url("https://example.test/x.mp4"),
            url("https://example.test/y.mp4"),
        );
    }

    /// `[A, B, A, D]` with the cursor on the second `A`, as a click on that row leaves it.
    fn repeated_current_on_last_occurrence() -> Playlist {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/a.mkv"),
                local("/media/b.mkv"),
                local("/media/a.mkv"),
                local("/media/d.mkv"),
            ],
            Some(&local("/media/a.mkv")),
            false,
        );
        assert!(playlist.set_current_index(2));
        playlist
    }

    #[test]
    fn queue_append_keeps_the_cursor_on_a_repeated_current_occurrence() {
        let mut playlist = repeated_current_on_last_occurrence();

        let count = playlist.queue_insert(
            Some(Path::new("/media/a.mkv")),
            None,
            vec![local("/media/c.mkv")],
            QueueInsertMode::Append,
        );

        assert_eq!(count, Some(1));
        assert_eq!(
            playlist.items(),
            [
                local("/media/a.mkv"),
                local("/media/b.mkv"),
                local("/media/a.mkv"),
                local("/media/d.mkv"),
                local("/media/c.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(2));
        assert_eq!(playlist.peek_next(), Some(&local("/media/d.mkv")));
    }

    #[test]
    fn queue_play_next_inserts_after_the_repeated_current_occurrence() {
        let mut playlist = repeated_current_on_last_occurrence();

        let count = playlist.queue_insert(
            Some(Path::new("/media/a.mkv")),
            None,
            vec![local("/media/c.mkv")],
            QueueInsertMode::PlayNext,
        );

        assert_eq!(count, Some(1));
        assert_eq!(
            playlist.items(),
            [
                local("/media/a.mkv"),
                local("/media/b.mkv"),
                local("/media/a.mkv"),
                local("/media/c.mkv"),
                local("/media/d.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(2));
        assert_eq!(playlist.peek_next(), Some(&local("/media/c.mkv")));
    }

    #[test]
    fn queue_play_next_moving_an_earlier_item_keeps_the_repeated_current_occurrence() {
        let mut playlist = repeated_current_on_last_occurrence();

        let count = playlist.queue_insert(
            Some(Path::new("/media/a.mkv")),
            None,
            vec![local("/media/b.mkv")],
            QueueInsertMode::PlayNext,
        );

        assert_eq!(count, Some(1));
        assert_eq!(
            playlist.items(),
            [
                local("/media/a.mkv"),
                local("/media/a.mkv"),
                local("/media/b.mkv"),
                local("/media/d.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(1));
        assert_eq!(playlist.peek_prev(), Some(&local("/media/a.mkv")));
        assert_eq!(playlist.peek_next(), Some(&local("/media/b.mkv")));
    }

    #[test]
    fn queue_play_next_after_a_repeated_url_current_uses_the_playing_occurrence() {
        let stream = "https://example.test/live";
        let mut playlist = Playlist::from_items(
            vec![url(stream), local("/media/b.mkv"), url(stream)],
            Some(&url(stream)),
            false,
        );
        assert!(playlist.set_current_index(2));

        let count = playlist.queue_insert(
            None,
            Some(stream),
            vec![local("/media/b.mkv"), local("/media/c.mkv")],
            QueueInsertMode::PlayNext,
        );

        assert_eq!(count, Some(2));
        assert_eq!(
            playlist.items(),
            [
                url(stream),
                url(stream),
                local("/media/b.mkv"),
                local("/media/c.mkv"),
            ]
        );
        assert_eq!(playlist.current_index(), Some(1));
    }

    #[test]
    fn queueable_entries_are_media_files_and_public_http_urls_only() {
        for item in [
            local("/media/current.mkv"),
            local("/media/Clip.MOV"),
            url("https://clips.example/cam/C0001.MP4?token=abc"),
            url("HTTP://clips.example:8080/clip.mov"),
            url("https://video.example/watch?v=abc"),
        ] {
            assert!(item.is_queueable(), "{item:?} should be queueable");
        }

        for item in [
            // Local paths the local load path refuses.
            local("/media/notes.txt"),
            local("/media/no-extension"),
            local("/media/subs.srt"),
            local("/media/list.m3u"),
            // mpv-internal protocols and other schemes mpv would open.
            url("edl://clip.mp4,0,10;clip.mp4,20,10"),
            url("lavfi://testsrc"),
            url("memory://data"),
            url("smb://nas/share/clip.mp4"),
            url("rtsp://camera.example/stream"),
            url("ftp://files.example/clip.mp4"),
            url("file:///media/clip.mp4"),
            url("ok-player://open?url=https%3A%2F%2Fclips.example%2Fa.mp4"),
            // http(s) without a usable host, with credentials, or with whitespace.
            url("https:///clip.mp4"),
            url("https://user@clips.example/clip.mp4"),
            url("https://clips.example\\evil/clip.mp4"),
            url("https://clips.example/a clip.mp4"),
            url("not a url"),
        ] {
            assert!(!item.is_queueable(), "{item:?} should not be queueable");
        }
    }

    #[test]
    fn reorder_moves_item_to_target_slot_after_removal() {
        let items = vec![
            local("/media/a.mkv"),
            local("/media/b.mkv"),
            url("https://example.test/c.mp4"),
            local("/media/d.mkv"),
        ];

        let mut playlist = Playlist::from_items(items.clone(), None, false);
        assert!(playlist.reorder(0, 2));
        assert_eq!(
            playlist.items(),
            [
                local("/media/b.mkv"),
                url("https://example.test/c.mp4"),
                local("/media/a.mkv"),
                local("/media/d.mkv"),
            ]
        );

        let mut playlist = Playlist::from_items(items, None, false);
        assert!(playlist.reorder(3, 1));
        assert_eq!(
            playlist.items(),
            [
                local("/media/a.mkv"),
                local("/media/d.mkv"),
                local("/media/b.mkv"),
                url("https://example.test/c.mp4"),
            ]
        );
    }

    /// What was asked for with Play Next stays next, whatever happens to other rows.
    #[test]
    fn a_row_that_goes_or_moves_deals_no_new_shuffled_order() {
        let rows: Vec<_> = (0..12).map(|n| local(&format!("/media/{n}.mkv"))).collect();
        let mut playlist = Playlist::from_items(rows.clone(), Some(&rows[3]), false);
        playlist.set_shuffle(true);
        let turns = |list: &Playlist| list.upcoming().into_iter().cloned().collect::<Vec<_>>();
        let mut before = turns(&playlist);
        assert_eq!(before.len(), 11);
        assert!(playlist.reorder(0, 7) && playlist.reorder(9, 2));
        assert_eq!(turns(&playlist), before);
        let index = playlist.items().iter().position(|it| it == &rows[5]);
        assert!(playlist.remove(index.unwrap()));
        before.retain(|row| row != &rows[5]);
        assert_eq!(turns(&playlist), before);
        assert_eq!(playlist.current(), Some(&rows[3]));
    }

    #[test]
    fn reorder_rejects_noop_or_out_of_range_moves() {
        let items = vec![local("/media/a.mkv"), local("/media/b.mkv")];
        let mut playlist = Playlist::from_items(items, None, false);

        assert!(!playlist.reorder(0, 0));
        assert!(!playlist.reorder(3, 0));
    }

    #[test]
    fn reorder_keeps_the_cursor_on_the_current_item() {
        let mut playlist = folder_playlist(r"C:\v\ep2.mkv");

        assert!(playlist.reorder(0, 2)); // ep1 moves behind ep10
        assert_eq!(playlist.current(), Some(&local(r"C:\v\ep2.mkv")));
        assert!(playlist.reorder(0, 1)); // the current item itself moves
        assert_eq!(playlist.current(), Some(&local(r"C:\v\ep2.mkv")));
        assert_eq!(playlist.current_index(), Some(1));
    }

    #[test]
    fn play_next_moves_an_existing_item_after_current() {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/a.mkv"),
                local("/media/b.mkv"),
                local("/media/c.mkv"),
                local("/media/d.mkv"),
            ],
            Some(&local("/media/b.mkv")),
            false,
        );

        assert!(playlist.play_next(3));
        assert_eq!(
            playlist.items(),
            [
                local("/media/a.mkv"),
                local("/media/b.mkv"),
                local("/media/d.mkv"),
                local("/media/c.mkv"),
            ]
        );
        assert_eq!(playlist.current(), Some(&local("/media/b.mkv")));
        assert!(!playlist.play_next(1));
        assert!(!playlist.play_next(2));
    }

    #[test]
    fn remove_keeps_at_least_one_item() {
        let mut playlist = Playlist::from_items(
            vec![
                local("/media/a.mkv"),
                url("https://example.test/b.mp4"),
                local("/media/c.mkv"),
            ],
            Some(&local("/media/a.mkv")),
            false,
        );

        assert!(playlist.remove(1));
        assert_eq!(
            playlist.items(),
            [local("/media/a.mkv"), local("/media/c.mkv")]
        );

        let mut solo = Playlist::from_items(vec![local("/media/a.mkv")], None, false);
        assert!(!solo.remove(0));
    }

    #[test]
    fn remove_refuses_the_playing_item_and_tracks_the_cursor() {
        let mut playlist = folder_playlist(r"C:\v\ep2.mkv");

        assert!(!playlist.remove(1)); // the playing row stays
        assert!(playlist.remove(0)); // removing before the cursor shifts it
        assert_eq!(playlist.current_index(), Some(0));
        assert_eq!(playlist.current(), Some(&local(r"C:\v\ep2.mkv")));
    }

    #[test]
    fn expanding_a_page_keeps_the_current_occurrence_modes_and_surrounding_queue() {
        let first = url("https://www.youtube.com/watch?v=fixture0001");
        let second = url("https://www.youtube.com/watch?v=fixture0002");
        let page = url("https://www.youtube.com/playlist?list=PLfixture");
        let last = local("/media/end.mp4");
        let items = vec![first.clone(), page.clone(), last.clone()];
        let mut playlist = Playlist::from_items(items.clone(), Some(&page), false);
        playlist.set_repeat(RepeatMode::All);
        assert!(!playlist.expand_current(vec![]));
        assert!(!playlist.expand_current(vec![url("smb://share/item.mp4")]));
        assert_eq!(playlist.items(), items);
        assert!(playlist.expand_current(vec![first.clone(), second.clone()]));
        assert_eq!(
            playlist.items(),
            [first.clone(), first, second.clone(), last]
        );
        assert_eq!(playlist.current_index(), Some(1));
        assert_eq!(playlist.peek_next(), Some(&second));
        assert_eq!(playlist.repeat(), RepeatMode::All);
    }

    #[test]
    fn saved_labels_follow_the_selected_repeat_through_expansion_removal_and_clear() {
        let video = url("https://www.youtube.com/watch?v=fixture0001");
        let page = url("https://www.youtube.com/playlist?list=PLfixture");
        let items = vec![video.clone(), page.clone(), video.clone()];
        let mut list = Playlist::from_items(items, Some(&page), false);
        let first = Some("Intro".to_owned());
        let last = Some("Encore".to_owned());
        list.set_labels(vec![first.clone(), None, last.clone()]);
        let unavailable = local("/media/outro.mp4");
        assert!(list.expand_current(vec![video.clone(), unavailable.clone()]));
        assert_eq!(list.labels(), &[first, None, None, last.clone()]);
        assert!(list.set_current_index(3));
        assert_eq!(list.remove_unavailable_source(&unavailable), 1);
        assert!(list.remove(0));
        assert_eq!(list.current_index(), Some(1));
        assert_eq!(list.labels(), &[None, last.clone()]);
        assert!(list.clear_queue());
        assert_eq!(list.items(), &[video]);
        assert_eq!(list.labels(), &[last]);
        list.clear();
        assert!(list.labels().is_empty());
    }

    /// What was heard does not come again, and what is left keeps its order.
    #[test]
    fn withdrawn_rows_leave_the_shuffled_order_of_the_rest() {
        let item = |n: usize| local(&format!("/media/{n}.flac"));
        for heard in 0..8 {
            let mut list = Playlist::from_items((0..8).map(item).collect(), Some(&item(0)), false);
            list.set_shuffle(true);
            for _ in 0..heard {
                let next = list.auto_advance_target_index().unwrap();
                list.commit_auto_advance(next);
            }
            let order = |list: &Playlist| -> Vec<_> {
                list.order
                    .iter()
                    .map(|&index| list.items[index].clone())
                    .collect()
            };
            let before = order(&list);
            let current = before[heard].clone();
            // The current row, and one more.
            let other = before[(heard + 3) % 8].clone();
            let gone = |row: &PlaylistItem| *row == current || *row == other;
            let follower = list.withdraw_matching(gone, |_| true).unwrap();
            let rest: Vec<_> = before.iter().filter(|row| !gone(row)).cloned().collect();
            assert_eq!(order(&list), rest, "{heard}");
            let after = before[heard..].iter().find(|row| !gone(row));
            assert_eq!(follower.wraps, after.is_none());
            assert_eq!(list.current(), after.or(rest.first()));
            assert_eq!(list.current_index(), Some(follower.index));
        }
    }

    /// Another refusal ends more songs while this one is carried out.
    #[test]
    fn a_row_is_asked_about_once_as_the_others_are_withdrawn() {
        let rows = ["/media/1.flac", "/media/2.flac", "/media/3.flac"].map(local);
        let mut list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
        let asked = std::cell::RefCell::new(Vec::new());
        let gone = |row: &PlaylistItem| {
            let again = asked.borrow().contains(row);
            asked.borrow_mut().push(row.clone());
            *row == rows[0] || again
        };
        let follower = list.withdraw_matching(gone, |_| true);
        assert_eq!(follower.map(|next| next.index), Some(0));
        assert_eq!((list.items(), list.current()), (&rows[1..], Some(&rows[1])));
    }

    #[test]
    fn a_withdrawn_row_that_is_not_the_current_one_moves_nothing() {
        let rows = ["/media/1.flac", "/media/2.flac", "/media/3.flac"].map(local);
        let mut list = Playlist::from_items(rows.to_vec(), Some(&rows[1]), false);
        assert_eq!(
            list.withdraw_matching(|row| *row == rows[0], |_| true),
            None
        );
        assert_eq!((list.len(), list.current()), (2, Some(&rows[1])));
        // Nothing that is left can play.
        assert_eq!(
            list.withdraw_matching(|row| *row == rows[1], |_| false),
            None
        );
        assert_eq!((list.items(), list.current()), (&rows[2..], None));
    }

    #[test]
    fn clear_queue_keeps_only_the_playing_item() {
        let mut playlist = folder_playlist(r"C:\v\ep2.mkv");

        assert!(playlist.clear_queue());
        assert_eq!(playlist.items(), [local(r"C:\v\ep2.mkv")]);
        assert_eq!(playlist.current_index(), Some(0));
        assert!(!playlist.clear_queue());
    }

    #[test]
    fn drop_target_index_maps_insertion_lines_to_reorder_slots() {
        assert_eq!(Playlist::drop_target_index(0, 2, false), Some(1));
        assert_eq!(Playlist::drop_target_index(0, 2, true), Some(2));
        assert_eq!(Playlist::drop_target_index(3, 1, false), Some(1));
        assert_eq!(Playlist::drop_target_index(3, 1, true), Some(2));
        assert_eq!(Playlist::drop_target_index(2, 2, false), None);
        assert_eq!(Playlist::drop_target_index(1, 2, false), None);
    }

    #[test]
    fn step_wrapping_wraps_at_both_ends_regardless_of_repeat() {
        let mut playlist = folder_playlist(r"C:\v\ep10.mkv"); // Repeat=Off

        assert_eq!(playlist.step_wrapping(1), Some(local(r"C:\v\ep1.mkv")));
        assert_eq!(playlist.step_wrapping(-1), Some(local(r"C:\v\ep10.mkv")));

        let mut solo = Playlist::from_items(vec![local("/media/a.mkv")], None, false);
        assert_eq!(solo.step_wrapping(1), None); // nothing to move to
    }

    #[test]
    fn auto_advance_toggle_gates_eof_advance_but_not_repeat_one() {
        let mut playlist = folder_playlist(r"C:\v\ep1.mkv");
        playlist.set_auto_advance(false);

        assert_eq!(playlist.auto_advance_target(), None);

        playlist.set_repeat(RepeatMode::One);
        assert_eq!(
            playlist.auto_advance_target(),
            Some(&local(r"C:\v\ep1.mkv"))
        );
    }

    #[test]
    fn reset_keeps_the_shuffle_cycle_for_same_folder_loads() {
        let season = season();
        let mut playlist = Playlist::from_items(season.clone(), Some(&season[0]), false);
        playlist.set_shuffle(true);
        let order = playlist.shuffled_order().unwrap().to_vec();
        let next = playlist.peek_next().cloned().expect("shuffled next exists");

        playlist.reset(season, &next); // sequential step: same items, next item
        assert_eq!(playlist.current(), Some(&next));
        assert_eq!(playlist.shuffled_order().unwrap(), order);

        playlist.reset(vec![local("/media/x.mkv")], &local("/media/x.mkv"));
        assert_eq!(playlist.items(), [local("/media/x.mkv")]);
        assert_eq!(playlist.current_index(), Some(0));
    }

    #[test]
    fn reset_with_identical_items_keeps_the_cursor_on_a_duplicate_occurrence() {
        let items = vec![
            local("/media/a.mkv"),
            local("/media/b.mkv"),
            local("/media/a.mkv"), // an M3U may repeat an entry
            local("/media/c.mkv"),
        ];
        let mut playlist = Playlist::from_items(items.clone(), Some(&items[0]), false);
        playlist.set_current_index(2);

        playlist.reset(items.clone(), &local("/media/a.mkv"));

        assert_eq!(playlist.current_index(), Some(2)); // stays on the later occurrence
        assert_eq!(playlist.peek_next(), Some(&local("/media/c.mkv"))); // neighbours follow it

        playlist.reset(items, &local("/media/b.mkv")); // cursor elsewhere → re-find by equality
        assert_eq!(playlist.current_index(), Some(1));
    }

    #[test]
    fn peek_wrapping_index_reports_the_target_without_moving_the_cursor() {
        let playlist = folder_playlist(r"C:\v\ep10.mkv"); // last item, Repeat=Off

        assert_eq!(playlist.peek_wrapping_index(1), Some(0)); // wraps to the first item
        assert_eq!(playlist.peek_wrapping_index(-1), Some(1));
        assert_eq!(playlist.current_index(), Some(2)); // peeking did not move the cursor

        let solo = Playlist::from_items(vec![local("/media/a.mkv")], None, false);
        assert_eq!(solo.peek_wrapping_index(1), None); // nothing to move to
    }

    #[test]
    fn step_wrapping_navigates_duplicate_entries_by_position() {
        let items = vec![
            local("/media/a.mkv"),
            local("/media/b.mkv"),
            local("/media/a.mkv"),
        ];
        let mut playlist = Playlist::from_items(items.clone(), Some(&items[0]), false);

        assert_eq!(playlist.step_wrapping(-1), Some(local("/media/a.mkv")));
        assert_eq!(playlist.current_index(), Some(2)); // wrapped to the last duplicate
        assert_eq!(playlist.step_wrapping(1), Some(local("/media/a.mkv")));
        assert_eq!(playlist.current_index(), Some(0)); // and back to the first
    }

    #[test]
    fn queue_edits_follow_the_selected_occurrence_after_a_repeat() {
        for current in [local("/media/song.flac"), url("https://example.com/song")] {
            let before = local("/media/b.flac");
            let after = local("/media/c.flac");
            let extra = local("/media/extra.flac");
            let (file, link) = match &current {
                PlaylistItem::Local(path) => (Some(path.as_path()), None),
                PlaylistItem::Url(link) => (None, Some(link.as_str())),
            };
            let original = vec![
                current.clone(),
                before.clone(),
                current.clone(),
                after.clone(),
            ];
            let mut list = Playlist::from_items(original, Some(&current), false);
            list.set_current_index(2);
            assert_eq!(
                list.queue_insert(file, link, vec![extra.clone()], QueueInsertMode::Append),
                Some(1)
            );
            assert_eq!(list.current_index(), Some(2));
            assert_eq!(
                list.queue_insert(file, link, vec![extra.clone()], QueueInsertMode::PlayNext),
                Some(1)
            );
            assert_eq!(list.current_index(), Some(2));
            assert_eq!(list.peek_next(), Some(&extra));
            assert_eq!(
                list.queue_insert(file, link, vec![before.clone()], QueueInsertMode::PlayNext),
                Some(1)
            );
            assert_eq!(list.current_index(), Some(1));
            assert_eq!(
                list.items(),
                &[current.clone(), current, before, extra, after]
            );
        }
    }

    #[test]
    fn automatic_skip_is_bounded_and_does_not_reshuffle_the_remaining_rows() {
        let items = vec![
            local("/media/a.mkv"),
            local("/media/b.mkv"),
            local("/media/c.mkv"),
            local("/media/d.mkv"),
        ];
        let mut playlist = Playlist::from_items(items.clone(), Some(&items[0]), false);
        playlist.set_shuffle(true);
        let order = playlist.order.clone();
        let next = playlist
            .auto_advance_matching(|item| item != &items[order[1]])
            .unwrap();
        assert_eq!(next, order[2]);
        playlist.commit_auto_advance(next);
        assert_eq!(playlist.auto_advance_target_index(), Some(order[3]));
        assert_eq!(
            playlist.auto_advance_matching(|item| item == &items[order[0]]),
            None
        );
        playlist.set_repeat(RepeatMode::All);
        let mut visits = 0;
        assert_eq!(
            playlist.auto_advance_matching(|_| {
                visits += 1;
                false
            }),
            None
        );
        assert_eq!(visits, 4);
        assert_eq!(
            playlist.auto_advance_matching(|item| item == &items[order[0]]),
            Some(order[0])
        );
        playlist.set_repeat(RepeatMode::One);
        assert_eq!(
            playlist.auto_advance_matching(|item| item != &items[next]),
            None
        );
        playlist.set_repeat(RepeatMode::Off);
        playlist.set_auto_advance(false);
        assert_eq!(playlist.auto_advance_matching(|_| true), None);
    }

    #[test]
    fn auto_advance_target_index_distinguishes_consecutive_duplicates() {
        let items = vec![
            local("/media/a.mkv"),
            local("/media/b.mkv"),
            local("/media/b.mkv"),
            local("/media/c.mkv"),
        ];
        let mut playlist = Playlist::from_items(items.clone(), Some(&items[1]), false);

        assert_eq!(playlist.auto_advance_target_index(), Some(2)); // the second b, not a replay
        playlist.set_current_index(2);
        assert_eq!(playlist.auto_advance_target_index(), Some(3)); // the chain reaches c

        playlist.set_repeat(RepeatMode::One);
        assert_eq!(playlist.auto_advance_target_index(), Some(2)); // Repeat=One replays in place
    }

    #[test]
    fn repeat_mode_settings_values_round_trip() {
        for mode in [RepeatMode::Off, RepeatMode::One, RepeatMode::All] {
            assert_eq!(RepeatMode::from_settings_value(mode.settings_value()), mode);
        }
        assert_eq!(RepeatMode::from_settings_value("garbage"), RepeatMode::Off);
        assert_eq!(RepeatMode::Off.cycle(), RepeatMode::One);
        assert_eq!(RepeatMode::One.cycle(), RepeatMode::All);
        assert_eq!(RepeatMode::All.cycle(), RepeatMode::Off);
    }

    #[test]
    fn playlist_item_parses_m3u_entries_and_formats_labels() {
        assert_eq!(
            PlaylistItem::from_m3u_entry("https://example.test/live/stream.mp3"),
            Some(url("https://example.test/live/stream.mp3"))
        );
        assert_eq!(
            PlaylistItem::from_m3u_entry("/media/a.mkv"),
            Some(local("/media/a.mkv"))
        );
        assert_eq!(PlaylistItem::from_m3u_entry("/media/readme.txt"), None);

        let item = local("/media/a.mkv");
        assert_eq!(item.display_name(), "a.mkv");
        assert_eq!(item.display_location(), "/media/a.mkv");
        assert_eq!(item.m3u_entry(), "/media/a.mkv");
        assert!(item.is_current(Some(Path::new("/media/a.mkv")), None));
        assert!(!item.is_current(None, Some("/media/a.mkv")));

        let stream = url("https://example.test/live/stream.mp3");
        assert_eq!(stream.display_name(), "stream.mp3");
        assert_eq!(stream.m3u_entry(), "https://example.test/live/stream.mp3");
        assert!(stream.is_current(None, Some("https://example.test/live/stream.mp3")));
    }
}

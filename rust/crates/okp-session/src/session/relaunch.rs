//! An opt-in, one-launch handoff of the primary queue. The profile
//! claim and final rename belong to the session. Only a worker probes media,
//! which may be on a sleeping or disconnected volume.
//!
//! The document of a YouTube video that waits for Play is deleted in four cases only:
//! - the video really played, in public;
//! - the viewer opened something else, in public;
//! - the viewer closed the video, in public;
//! - the viewer cleared the history, removed a row of this queue from it, or switched resuming
//!   off. That counts in a private session as well.
//!
//! A private session, a link, a folder being read, a cancelled lookup and a quit never delete it.
//!
//! What the viewer adds while such a queue, or one that this launch cannot show, is on the disk is
//! kept beside it and joins it when it is shown ([`ResumeQueue::save_added`]).
//!
//! The shared document of a queue that this launch has not shown follows the rule of
//! [`Unshown`], as in every shell.
use super::*;
use crate::playlist::{AddedRows, KeptQueue, LibraryChange};
use crate::protocol::PlaylistState;
use okp_core::play_on::{self, PlayOn};
use okp_core::queue_resume::{self, ResumeQueue, Slot, Unshown};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

/// Upper bound on preparing `queue-resume.json` during quit. Long enough to
/// survive local `sync_all()` / journal flush contention on busy disks, while
/// still bounding shutdown if the current media file sits on a sleeping or
/// disconnected volume.
pub(super) const QUIT_SAVE_TIMEOUT: Duration = Duration::from_millis(1_500);

/// The documents this shell writes ([`slot`]).
const SLOTS: [Slot; 2] = [Slot::Shared, Slot::YouTube];

/// Fresh, profile-bound authorization for persisted Jellyfin queue entries.
/// Returns one fresh `okpjellyfin://` stream URI per requested reference (in
/// order, with unavailable rows marked unavailable), or `None` when signed out,
/// in private mode, or the active profile does not match.
///
/// The session reads it when it restores the queue, not when the read
/// starts. Without one, a queue whose current row is a Jellyfin item stays
/// saved and waits for it; any other queue restores with its Jellyfin rows
/// marked unavailable. Installing one later authorizes those rows in place,
/// and until then a quit saves their references again.
pub type JellyfinAuthorizer =
    Arc<dyn Fn(&[queue_resume::JellyfinRef]) -> Option<Vec<String>> + Send + Sync>;

pub(super) enum Read {
    /// A validated queue. Jellyfin rows still need a decision.
    Queue(ResumeQueue),
    /// Nobody can use the document. When its disk has failed, the worker says nothing.
    Stale,
    /// The answer for the waiting queue, or `None` when the active client
    /// refused its rows.
    Authorized(Option<Vec<String>>),
}

/// Fresh streams for restored rows that were shown as unavailable.
type AuthorizedRows = Vec<(PlaylistItem, String)>;

/// Whether the row at this address belongs to an account that is not signed in.
fn waits_for_account(stream: &str) -> bool {
    okp_core::jellyfin::is_resume_placeholder(stream)
}

/// The same for a row that is not known to be another viewer's.
fn waits_for_own_account(row: &PlaylistItem) -> bool {
    row.url().is_some_and(|url| {
        waits_for_account(url) && !okp_core::jellyfin::is_row_of_another_viewer(url)
    })
}

fn authorize(
    authorizer: &JellyfinAuthorizer,
    refs: &[queue_resume::JellyfinRef],
) -> Option<Vec<String>> {
    authorizer(refs).filter(|streams| {
        streams.len() == refs.len()
            && streams
                .iter()
                .all(|url| okp_core::jellyfin::is_direct_play(url))
    })
}

/// What a shell sets up by itself while it starts. Every other command is the viewer's, who then
/// decides what plays.
pub(super) fn leaves_play_on(command: &Command) -> bool {
    matches!(
        command,
        Command::PlayOn { .. }
            | Command::RestoreQueue {}
            | Command::ConfigureUrlResolver { .. }
            | Command::PrefetchUrl { .. }
            | Command::SetUriSchemeHandling { .. }
    )
}

struct PrivateLocal {
    generation: u64,
    return_to_history: bool,
}

struct PublicPlayhead {
    generation: u64,
    before_private: f64,
    at_return: Option<f64>,
}

#[derive(Default)]
pub(super) struct Relaunch {
    profile: Option<PathBuf>,
    attempted: bool,
    pending: Option<Receiver<Read>>,
    // The shared document, which this launch has not shown.
    unshown: Option<Unshown>,
    // It holds the queue that waited for its account, and that this launch gave up.
    waited: Option<ResumeQueue>,
    authorizer: Option<JellyfinAuthorizer>,
    signal: Option<Arc<Signal>>,
    // A queue whose current Jellyfin row is not authorized yet. Its document
    // is put back on disk, and a quit saves it again, until something else
    // opens or the queue restores.
    waiting: Option<ResumeQueue>,
    // The waiting queue was refused and its other rows are in Up Next. The
    // user decides what plays, so a late authorizer must not start it.
    shown: bool,
    // What waits for Play with nothing open, and where it starts: the YouTube page of the last
    // launch, or whatever is in front of films of Play Next. It is current in Up Next, and opens
    // when the viewer presses Play or picks it, and its document stays until it plays.
    page: Option<(PlaylistItem, f64)>,
    // Files that have left while the saved queue is read, which may hold them.
    left_unread: Vec<PathBuf>,
    // The saved queue being read is one around such a page.
    reads_page: bool,
    // The disk has such a queue, and this launch has not shown it: it is still being read, could not
    // be, or came when something else waited already.
    page_unshown: bool,
    // What the last launches have left beside a queue that they could not show. It has not been in
    // Up Next in this one.
    added_before: Option<ResumeQueue>,
    // What the viewer has removed from the history while it stands in Up Next beside a queue that
    // nobody has seen. The rest of Up Next is kept without it.
    not_kept: Vec<PlaylistItem>,
    // Up Next around the page as a private session found it. It comes back, and the page waits
    // again, once nothing of that session is open.
    public_queue: Option<KeptQueue>,
    // macOS checkpoints the whole queue and closes media whose grants must be reissued.
    pub(super) closes_on_private_switch: bool,
    private_local: Option<PrivateLocal>,
    // Until playback advances again in public, quit at the last public place.
    public_playhead: Option<PublicPlayhead>,
    // The current row was playing or paused, rather than merely waiting for Play.
    reopen_paused: bool,
    // Only our own crash recovery document may be consumed on a normal return.
    checkpoint: Option<Unshown>,
    album: okp_core::album_queue::handoff::AlbumHandoff,
    // The film that came back and the place it was loaded at, until the engine says where it is.
    // Its document is gone already, so a quit meanwhile writes the queue from here.
    pub(super) restoring: Option<(PlaylistItem, f64)>,
    // The film may go on by itself when it is back, as it played before an update.
    pub(super) play_on: Option<PlayOn>,
    // The open of the page that went on by itself so, by `user_open_serial`.
    went_on: Option<u64>,
    // The last launch ended in the ordinary way and outside a private session.
    quit_in_public: bool,
    // The last change of the library that Up Next went through.
    library: u64,
    // There was one since the rows were asked for the last time.
    asks_again: bool,
    // Wakes the session when there is another one.
    _library_watcher: Option<Arc<dyn Fn() + Send + Sync>>,
    // The films of the library in Up Next, by address. A content policy takes the reference of an
    // address away while its film plays on.
    films: HashMap<String, queue_resume::JellyfinRef>,
    // Play was pressed for the page, which waits for its account.
    play_asked: Option<PlayAsked>,
    // The place of the page in the last playlist the shell was sent, and whether Play was asked for.
    announced: (Option<u64>, bool),
    rows: Option<Receiver<AuthorizedRows>>,
    // Bumped under its lock when the put-back document is dropped. A worker
    // publishes that document under the same lock only if the count is
    // unchanged, so a dropped queue cannot reappear on disk.
    superseded: Arc<Mutex<u64>>,
    generation: u64,
    // `QUIT_SAVE_TIMEOUT`, unless a test lifted it.
    quit_save_timeout: Duration,
    // How long of it the disk of the current file has to answer. The rest is for the document.
    quit_answer_timeout: Duration,
    // Only a successful new open may release a forgotten queue.
    forgotten: bool,
    pub(super) privacy_serial: u64,
    pub(super) public_scan: bool,
}

/// How long a press of Play is remembered. A film that starts long after it would only surprise.
const PLAY_ASKED_FOR: Duration = Duration::from_secs(60);

/// A press of Play that could not open the page yet.
struct PlayAsked {
    until: Instant,
    // The last thing the viewer opened then. Any other open ends the wish.
    serial: u64,
}

impl Relaunch {
    /// The viewer wants something else, or what waited is not there any more.
    pub(super) fn forget_play_asked(&mut self) {
        self.play_asked = None;
    }

    /// When the press of Play is forgotten, for the thread that polls.
    pub(super) fn play_asked_until(&self) -> Option<Instant> {
        self.play_asked.as_ref().map(|asked| asked.until)
    }

    #[cfg(test)]
    pub(super) fn play_was_asked_long_ago(&mut self) {
        self.play_asked.as_mut().unwrap().until = Instant::now();
    }

    pub(super) fn new(settings: Option<&SettingsStore>, signal: Arc<Signal>) -> Self {
        let wakes = Arc::clone(&signal);
        let watcher: Arc<dyn Fn() + Send + Sync> = Arc::new(move || wakes.notify());
        okp_core::jellyfin::watch_rows(&watcher);
        let profile = settings.and_then(|s| s.path().parent()).map(Path::to_owned);
        Self {
            quit_in_public: profile.as_deref().is_some_and(play_on::take_mark),
            signal: Some(signal),
            library: okp_core::jellyfin::row_changes(),
            _library_watcher: Some(watcher),
            profile,
            quit_save_timeout: QUIT_SAVE_TIMEOUT,
            quit_answer_timeout: QUIT_SAVE_TIMEOUT / 2,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        self.pending.is_some()
    }

    /// The library has said nothing that the rows of Up Next still wait for.
    #[cfg(test)]
    pub(super) fn settled(&self) -> bool {
        !self.asks_again && self.rows.is_none() && self.library == okp_core::jellyfin::row_changes()
    }

    #[cfg(test)]
    pub(super) fn holding(&self) -> bool {
        self.waiting.is_some() && self.pending.is_none()
    }

    #[cfg(test)]
    pub(super) fn films_known(&self) -> usize {
        self.films.len()
    }

    #[cfg(test)]
    pub(super) fn waits(&self) -> bool {
        self.waiting.is_some()
    }

    /// A slow read of a queue around a YouTube page. The test sends what it found.
    #[cfg(test)]
    pub(super) fn start_reading_page(&mut self) -> mpsc::Sender<Read> {
        (self.reads_page, self.page_unshown) = (true, true);
        self.start_read()
    }

    /// The disk of the saved queue does not answer.
    #[cfg(test)]
    pub(super) fn start_silent_read(&mut self, document: Unshown) -> mpsc::Sender<Read> {
        self.unshown = Some(document);
        self.start_read()
    }

    pub(super) fn start_read(&mut self) -> mpsc::Sender<Read> {
        let (send, receive) = mpsc::channel();
        self.pending = Some(receive);
        self.left_unread.clear();
        send
    }

    /// Only before the queue is asked for, after an ordinary quit, and from a press that still counts.
    pub(super) fn may_play_on(&mut self, pressed: &str) -> DispatchResult {
        let may = std::mem::take(&mut self.quit_in_public) && !self.attempted;
        self.play_on =
            PlayOn::read(pressed).filter(|it| may && it.in_time(std::time::SystemTime::now()));
        if self.play_on.is_some() {
            DispatchResult::Applied {}
        } else {
            DispatchResult::NoOp {}
        }
    }

    pub(super) fn cancel(&mut self) {
        self.attempted = true;
        self.play_on = None;
        self.pending = None;
        if let Some(queue) = self.waiting.take() {
            self.waited = Some(queue);
        }
        self.shown = false;
        self.page = None;
        self.reads_page = false;
        self.public_queue = None;
        self.reopen_paused = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Stop everything that would restore a queue by itself, but not the page that waits or is
    /// being read.
    fn cancel_but_page(&mut self) {
        let page = self.page.take();
        let queue = self.public_queue.take();
        let reopen = self.reopen_paused;
        let read = self
            .is_reading_page()
            .then(|| self.pending.take())
            .flatten();
        self.cancel();
        self.page = page;
        self.public_queue = queue;
        self.reopen_paused = reopen;
        self.reads_page = read.is_some();
        self.pending = read;
    }

    /// Something else opens. In public it replaces the queue that waits, so the document kept
    /// for that must not come back on the next launch.
    pub(super) fn replaced(&mut self, public: bool) {
        self.restoring = None;
        self.page_unshown &= !public;
        if !public {
            self.cancel_but_page();
        } else if self.waiting.is_some() || self.waited.is_some() {
            self.discard_queue();
        } else {
            self.cancel();
            if let Some(document) = self.unshown.take() {
                let _ = document.take_away();
            }
            self.clear(&[Slot::YouTube]);
        }
    }

    /// Drop the documents of these slots, including one that a worker is still writing.
    fn clear(&self, slots: &[Slot]) {
        let mut superseded = lock(&self.superseded);
        *superseded = superseded.wrapping_add(1);
        if let Some(profile) = &self.profile {
            for slot in slots {
                let _ = queue_resume::clear_in(profile, *slot);
            }
            if slots.len() == SLOTS.len() {
                let _ = queue_resume::forget_play_next(profile);
                if let Some(added) = &self.added_before {
                    // Whose these films are has to stay known as long as they do.
                    okp_core::jellyfin::learn_viewers(profile);
                    let films = added.jellyfin_refs();
                    let profiles = films.iter().map(|film| &*film.profile);
                    let _ = okp_core::jellyfin::save_viewers(profile, profiles);
                } else {
                    let _ = okp_core::jellyfin::forget_viewers(profile);
                    let _ = queue_resume::forget_added(profile);
                }
            }
        }
    }

    /// What waited for Play is gone, and its document with it. A saved queue that this launch has not
    /// shown is another one, and stays on the disk.
    fn clear_page(&self) {
        let slots: &[Slot] = if self.page_unshown {
            &[]
        } else if self.has_unshown() {
            &[Slot::YouTube]
        } else {
            &SLOTS
        };
        self.clear(slots);
    }

    /// Nothing of what earlier launches have added is unseen, and what is left of it is elsewhere.
    fn forget_added(&self) {
        if let Some(profile) = self
            .profile
            .as_ref()
            .filter(|_| self.added_before.is_none())
        {
            let _ = queue_resume::forget_added(profile);
        }
    }

    /// The disk has a queue that this launch has not shown. Only what plays replaces it.
    fn has_unshown(&self) -> bool {
        self.unshown.is_some()
            || self.waited.is_some()
            || self.waiting.is_some()
            || self.page_unshown
    }

    /// Something may open, but nothing does yet: a link may be refused or only add to Up Next,
    /// and a folder may hold nothing that plays. A queue that would start by itself gives way
    /// at once, and stays on disk until something opens. The page goes on waiting.
    pub(super) fn gives_way(&mut self) {
        self.cancel_but_page();
    }

    pub(super) fn is_reading_page(&self) -> bool {
        self.reads_page && self.pending.is_some()
    }

    fn finish_checkpoint(&mut self) {
        if let Some(document) = self.checkpoint.take() {
            let _ = document.take_away();
        }
    }

    /// The file `gone` went to the Trash. Unlike what the viewer takes out of History it costs a
    /// queue that waits, or is put away, only its own rows.
    /// Returns whether the queue that waits for Play has gone with it, unread.
    fn file_left(&mut self, gone: &Path) -> bool {
        let source = PlaylistItem::Local(gone.to_owned());
        self.source_left_added(&source);
        if let Some(document) = self.checkpoint.take() {
            self.checkpoint = document.without_file(gone).unwrap_or(Some(document));
        }
        let went = self.page_unshown && self.page_loses(gone);
        if self.pending.is_some() {
            self.left_unread.push(gone.to_owned());
        }
        if let Some(document) = self.unshown.take() {
            // Kept as it is when it cannot be written: rather that than no queue.
            self.unshown = document.without_file(gone).unwrap_or(Some(document));
        } else if let Some(profile) = self.profile.as_ref()
            && (self.waited.is_some() || self.waiting.is_some())
        {
            // A worker may still be writing the queue with these rows.
            let mut superseded = lock(&self.superseded);
            *superseded = superseded.wrapping_add(1);
            let _ = queue_resume::leave_out(profile, Slot::Shared, gone);
        }
        for queue in [&mut self.waiting, &mut self.waited] {
            *queue = queue.take().and_then(|queue| queue.without_file(gone));
        }
        if let Some(put_back) = self.put_back() {
            let _ = thread::Builder::new()
                .name("queue-resume-keep".into())
                .spawn(put_back);
        }
        if let Some(queue) = &mut self.public_queue {
            queue.file_left(&source);
        }
        went
    }

    /// The unread document of the page loses the rows of this file. Returns whether that was the end of
    /// it: the queue stops there.
    fn page_loses(&mut self, gone: &Path) -> bool {
        let Some(profile) = self.profile.clone() else {
            return false;
        };
        let _ = queue_resume::leave_out(&profile, Slot::YouTube, gone);
        let went = queue_resume::at_its_place(&profile, Slot::YouTube).is_none();
        if went {
            self.page_goes();
        }
        went
    }

    /// The queue that waits for Play goes unread.
    fn page_goes(&mut self) {
        if self.is_reading_page() {
            self.pending = None;
        }
        (self.reads_page, self.page_unshown) = (false, false);
        self.clear(&[Slot::YouTube]);
    }

    /// A source leaves what the last launches have added.
    fn source_left_added(&mut self, source: &PlaylistItem) {
        let Some(added) = self.added_before.take_if(|it| it.contains(source)) else {
            return;
        };
        self.added_before = added.without_source(source);
        if let Some(profile) = &self.profile {
            let _ = match &self.added_before {
                Some(left) => left.save_added(profile),
                None => queue_resume::forget_added(profile),
            };
        }
    }

    /// The viewer has removed this from the history. A queue that nobody has seen in this launch goes
    /// with it, as one that is in sight does.
    fn forget_unseen(&mut self, source: &PlaylistItem) {
        self.source_left_added(source);
        let Some(profile) = self.profile.clone() else {
            return;
        };
        if self.page_unshown && queue_resume::has_source(&profile, Slot::YouTube, source) {
            self.page_goes();
        }
        let kept =
            |queue: &Option<ResumeQueue>| queue.as_ref().is_some_and(|it| it.contains(source));
        let waits = kept(&self.waiting) || kept(&self.waited);
        if waits
            || self.unshown.is_some() && queue_resume::has_source(&profile, Slot::Shared, source)
        {
            if !self.reads_page {
                self.pending = None;
            }
            (self.waiting, self.waited, self.shown) = (None, None, false);
            if let Some(document) = self.unshown.take() {
                let _ = document.take_away();
            }
            self.clear(&[Slot::Shared]);
        }
    }

    /// Writes the document of the queue that waits or has waited, unless it is on disk or was
    /// dropped since.
    fn put_back(&self) -> Option<impl FnOnce() + Send + use<>> {
        let profile = self.profile.clone().filter(|_| !self.forgotten)?;
        let queue = self.waiting.clone().or_else(|| self.waited.clone())?;
        let superseded = Arc::clone(&self.superseded);
        let count = *lock(&superseded);
        // It has the rows that the last launches could only write beside it.
        let joined = self.added_before.is_none();
        Some(move || {
            // Probe and write outside the lock; publish under it.
            if let Ok(prepared) = queue_resume::prepare(&profile, &queue) {
                let superseded = lock(&superseded);
                if *superseded == count && prepared.commit_if_absent().is_ok() && joined {
                    let _ = queue.save_play_next(&profile);
                    let _ = queue_resume::forget_added(&profile);
                }
            }
        })
    }

    pub(super) fn discard(&mut self) {
        if let Some(profile) = &self.profile {
            self.album.clear(profile);
        }
        self.added_before = None;
        self.discard_queue();
    }

    /// The saved queue goes. What the last launches have added beside it, and nobody has seen, stays.
    pub(super) fn discard_queue(&mut self) {
        self.cancel();
        self.restoring = None;
        self.unshown = None;
        self.waited = None;
        self.page_unshown = false;
        self.clear(&SLOTS);
    }
}

impl State {
    pub(super) fn new_queue_open(&mut self, result: &DispatchResult) {
        let private = self.history.is_private();
        let public_scan = !private && matches!(result, DispatchResult::Applied {});
        if public_scan && !self.relaunch.public_scan && self.playlist.is_guest() {
            self.playlist.discard_pending_additions();
        }
        self.relaunch.public_scan = public_scan;
        if matches!(result, DispatchResult::Accepted { .. }) {
            self.playlist.set_guest(private);
            self.relaunch.asks_again |= !private && self.playlist.awaits_account();
            // The queue of before a private session comes back, forgotten or not.
            if !private {
                self.relaunch.forgotten = false;
                self.relaunch.not_kept.clear();
            }
        } else if matches!(result, DispatchResult::Failed { .. }) {
            // The queue is the new one all the same, and its next rows can be played.
            self.relaunch.asks_again |= !private && self.playlist.awaits_account();
            self.playlist.set_guest(private);
        } else if private && matches!(result, DispatchResult::Applied {}) {
            self.playlist.set_guest(true);
        }
        self.sync_url_privacy();
    }

    pub(super) fn history_relaunch_boundary(&mut self, action: &HistoryAction) {
        match action {
            HistoryAction::SetPrivate { enabled } if *enabled != self.history.is_private() => {
                // An off-thread link validation may finish on the other side
                // of the privacy boundary. Invalidate it without joining it.
                self.user_open_serial = self.user_open_serial.wrapping_add(1);
                self.relaunch.privacy_serial = self.user_open_serial;
                if *enabled {
                    // A quit that was called off has left one, and no quit follows after a crash.
                    if let Some(profile) = &self.relaunch.profile {
                        let _ = play_on::take_mark(profile);
                    }
                    // The page is from before this session and goes on waiting.
                    if self.relaunch.closes_on_private_switch {
                        self.queue_waits_aside();
                    } else if self.relaunch.page.is_some() && self.relaunch.public_queue.is_none() {
                        let mut queue = self.playlist.keep_queue();
                        let in_front = self.relaunch.page.as_ref().map(|(row, _)| row)
                            == queue.list().current();
                        queue.wait_for_account();
                        if in_front
                            && let Some((row, _)) = &mut self.relaunch.page
                            && let Some(front) = queue.list().current()
                        {
                            row.clone_from(front);
                        }
                        self.relaunch.public_queue = Some(queue);
                        self.playlist.films_stay_behind();
                    } else {
                        self.films_wait_aside();
                    }
                    self.relaunch.cancel_but_page();
                    self.relaunch.rows = None;
                    self.playlist.set_guest(true);
                    if let Some(playlist) = self.changed_playlist() {
                        self.queue.set_playlist(playlist);
                    }
                } else {
                    self.relaunch.finish_checkpoint();
                    self.private_films_end();
                }
            }
            HistoryAction::Clear {} => {
                let (waiting, shown) = (self.relaunch.waiting.take(), self.relaunch.shown);
                let page = self.relaunch.page.take();
                let queue = self.relaunch.public_queue.take();
                self.relaunch.discard();
                self.relaunch.forgotten = true;
                self.relaunch.page = page.map(|(row, _)| (row, 0.0));
                self.relaunch.public_queue = queue;
                if let Some(mut queue) = waiting {
                    // Its title was not seen in this run, so it stays, and only its place goes.
                    // It is not saved again: this queue was part of the history.
                    queue.position = 0.0;
                    self.relaunch.waiting = Some(queue);
                    self.relaunch.shown = shown;
                    if !shown && self.relaunch.authorizer.is_some() && self.can_restore() {
                        self.authorize_waiting(false); // an answer on its way was for the old place
                    }
                }
            }
            HistoryAction::CommitTrashed { source } => {
                if let PlaylistItem::Local(gone) = source.to_item()
                    && self.relaunch.file_left(&gone)
                {
                    self.show_added();
                }
                return;
            }
            HistoryAction::Remove { source } => {
                let item = source.to_item();
                let open = queue_resume::contains_source(self.playlist.list(), &item);
                if self.relaunch.has_unshown() {
                    // Only what is in that queue costs it, and nobody else has to pay.
                    self.relaunch.restoring = None;
                    // What a private session put aside is kept too.
                    let kept = match &self.relaunch.public_queue {
                        Some(queue) => queue_resume::contains_source(queue.list(), &item),
                        None => open,
                    };
                    if kept {
                        self.relaunch.not_kept.push(item.clone());
                    }
                    // It still opens in this run, from its start.
                    if let Some((row, place)) = &mut self.relaunch.page
                        && same_source(row, &item)
                    {
                        *place = 0.0;
                    }
                    self.relaunch.forget_unseen(&item);
                    self.relaunch.public_scan = false;
                    return;
                }
                if self.relaunch.public_queue.is_none() && (self.playlist.is_reading() || open) {
                    self.relaunch.forgotten = true;
                }
                let around_page = match &self.relaunch.public_queue {
                    Some(queue) => queue_resume::contains_source(queue.list(), &item),
                    None => open,
                };
                if self.relaunch.page.is_none() {
                    // The place of another film is no business of this entry.
                    let restoring = self.relaunch.restoring.take();
                    self.relaunch.discard_queue();
                    self.relaunch.restoring = restoring.filter(|(row, _)| !same_source(row, &item));
                } else if around_page {
                    // It still opens in this run, the removed video itself from its start.
                    let page = self.relaunch.page.take();
                    let queue = self.relaunch.public_queue.take();
                    self.relaunch.discard_queue();
                    self.relaunch.forgotten = true;
                    self.relaunch.page = page.map(|(row, place)| {
                        let removed = same_source(&row, &item);
                        (row, if removed { 0.0 } else { place })
                    });
                    self.relaunch.public_queue = queue;
                }
                self.relaunch.forget_unseen(&item);
            }
            _ => return,
        }
        self.relaunch.public_scan = false;
    }

    /// A step to another row replaces a queue that waits for authorization.
    /// A step in an empty Up Next plays nothing, and one to an unavailable
    /// row only reports that, so neither replaces it. `from` is the row it left: Retry opens the
    /// same one again.
    pub(super) fn step_replaces_queue(&mut self, from: Option<usize>, result: &DispatchResult) {
        let opened = matches!(
            result,
            DispatchResult::Accepted { .. } | DispatchResult::Failed { .. }
        );
        let unavailable = matches!(
            &self.machine.machine().snapshot().source,
            Some(PlaylistItem::Url(url))
                if okp_core::jellyfin::is_unavailable_playlist_stream(url)
        );
        if opened && !unavailable {
            let private = self.history.is_private() || self.playlist.is_guest();
            let list = self.playlist.list();
            let again = !private && from.is_some() && list.current_index() == from;
            let restoring = self.restoring_row().filter(|_| again);
            self.replaced(!private);
            self.relaunch.restoring = restoring;
        }
    }

    /// The film that came back or failed, while it is the current row, and where it starts.
    fn restoring_row(&self) -> Option<(PlaylistItem, f64)> {
        let restoring = self.relaunch.restoring.clone();
        restoring.filter(|(row, _)| self.playlist.list().current() == Some(row))
    }

    /// The file of a Retry that stays alone in Up Next: an open of the source whose failure is shown,
    /// which was opened without its folder. Opened as anything else it would bring that along, which
    /// the viewer has not asked for.
    pub(super) fn retry_alone(&self, command: &Command) -> Option<PlaylistItem> {
        let Command::Open {
            source,
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        } = command
        else {
            return None;
        };
        let file = source.to_item();
        let again = self.end_failed
            && self.playlist.is_alone(&file)
            && self.machine.machine().snapshot().source.as_ref() == Some(&file);
        again.then_some(file)
    }

    /// Retry of the film that came back alone in Up Next, which opens it as anything else.
    pub(super) fn retries_restored(&self, command: &Command) -> Option<(PlaylistItem, f64)> {
        let Command::Open {
            source,
            resume_from: None,
            ..
        } = command
        else {
            return None;
        };
        let private = self.history.is_private() || self.playlist.is_guest();
        self.restoring_row().filter(|(row, _)| {
            !private && self.playlist.list().len() == 1 && source.to_item() == *row
        })
    }

    pub(super) fn retry_restored(&mut self, restoring: Option<(PlaylistItem, f64)>) {
        self.relaunch.restoring = restoring;
    }

    pub(super) fn begin_relaunch(&mut self, signal: Arc<Signal>) -> DispatchResult {
        if self.relaunch.attempted
            || !self.history.can_resume()
            || self.machine.machine().snapshot().source.is_some()
            || self.playlist.is_reading()
        {
            return DispatchResult::NoOp {};
        }
        self.relaunch.attempted = true;
        let Some(profile) = &self.relaunch.profile else {
            return DispatchResult::NoOp {};
        };
        self.relaunch.added_before = ResumeQueue::saved_added(profile);
        type Reading = Box<dyn FnOnce() -> std::io::Result<Option<ResumeQueue>> + Send>;
        let mut unshown = None;
        let read: Reading = if queue_resume::latest(profile) == Some(Slot::YouTube) {
            let _ = queue_resume::clear(profile);
            let Ok(Some(stored)) = queue_resume::waiting(profile, Slot::YouTube) else {
                return self.show_added();
            };
            (self.relaunch.reads_page, self.relaunch.page_unshown) = (true, true);
            Box::new(move || stored.read())
        } else {
            let (document, stored) = match queue_resume::claim(profile) {
                Ok(Some(found)) => found,
                Ok(None) => return self.show_added(),
                Err(_) => {
                    self.relaunch.unshown = queue_resume::at_its_place(profile, Slot::Shared);
                    return self.show_added();
                }
            };
            let _ = queue_resume::clear_in(profile, Slot::YouTube);
            unshown = Some(document);
            Box::new(move || stored.read())
        };
        let folder = profile.clone();
        let send = self.relaunch.start_read();
        self.relaunch.unshown = unshown;
        let result = thread::Builder::new()
            .name("queue-resume".into())
            .spawn(move || {
                okp_core::jellyfin::learn_viewers(&folder);
                if let Ok(answer) = read() {
                    let answer = answer.map(|queue| queue.learn_play_next(&folder));
                    let _ = send.send(answer.map_or(Read::Stale, Read::Queue));
                }
                drop(send);
                signal.notify();
            });
        if result.is_err() {
            self.relaunch.cancel();
            return rejected(RejectReason::Unavailable);
        }
        DispatchResult::Applied {}
    }

    fn can_restore(&self) -> bool {
        self.history.can_resume()
            && self.machine.machine().snapshot().source.is_none()
            && !self.playlist.is_reading()
            // Something waits for Play already, and nothing opens over it by itself.
            && self.relaunch.page.is_none()
    }

    pub(super) fn poll_relaunch(&mut self, engine: &dyn Engine) {
        let current = self.machine.machine().snapshot();
        if self.relaunch.public_playhead.as_ref().is_some_and(|place| {
            place.generation != self.source_generation
                || (!self.history.is_private()
                    && current.status == PlaybackStatus::Playing
                    && current.time_pos.is_some()
                    && current.time_pos != place.at_return)
        }) {
            self.relaunch.public_playhead = None;
        }
        self.poll_library();
        self.poll_authorized_rows();
        self.play_what_was_asked(engine);
        self.reopen_after_private(engine);
        self.ask_for_rows_again();
        self.poll_page();
        self.play_on_from_page(engine);
        self.poll_restoring(engine);
        let guest = self.history.is_private() || self.playlist.is_guest();
        if guest && self.relaunch.is_reading_page() {
            return; // the queue shows once the private session is over
        }
        let Some(read) = &self.relaunch.pending else {
            return;
        };
        let result = read.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        self.relaunch.pending = None;
        let mut left = std::mem::take(&mut self.relaunch.left_unread).into_iter();
        match result {
            Ok(Read::Stale) => {
                self.relaunch.page_unshown = false;
                if let Some(document) = self.relaunch.unshown.take() {
                    let _ = document.take_away();
                }
                self.show_added();
            }
            Ok(Read::Queue(queue)) => {
                if !self.can_restore() {
                    return; // it stays on disk until something opens
                }
                // Before anything of it opens.
                if let Some(document) = self.relaunch.unshown.take() {
                    match document.take_away() {
                        Ok(true) => {}
                        Ok(false) => return, // another launch has it
                        Err(_) => {
                            self.relaunch.unshown = Some(document);
                            return;
                        }
                    }
                }
                let Some(queue) = left.try_fold(queue, |queue, gone| queue.without_file(&gone))
                else {
                    // It stopped in a file that is gone.
                    if self.relaunch.reads_page {
                        self.relaunch.page_goes();
                    }
                    self.show_added();
                    return;
                };
                let queue = self.with_added(queue);
                if queue.current_is_youtube() || self.relaunch.reads_page {
                    self.show_page(queue);
                } else if !queue.has_jellyfin() {
                    self.restore_queue(engine, queue, Vec::new());
                } else if self.relaunch.authorizer.is_none() && !queue.current_is_jellyfin() {
                    // Nothing can authorize the Jellyfin rows yet, but the
                    // current row does not need them.
                    let rows = queue.unavailable_jellyfin_rows();
                    self.restore_queue(engine, queue, rows);
                } else {
                    self.relaunch.waiting = Some(queue);
                    self.authorize_waiting(true);
                }
            }
            Ok(Read::Authorized(streams)) => {
                if !self.can_restore() {
                    self.relaunch.gives_way();
                    return;
                }
                let Some(queue) = self.relaunch.waiting.take() else {
                    return;
                };
                // Signed out or another profile: the rows stay, unavailable.
                let streams = streams.unwrap_or_else(|| queue.unavailable_jellyfin_rows());
                if queue.current_source(&streams).is_some() {
                    // The document put back while waiting is consumed, as a
                    // read without Jellyfin rows would be.
                    self.relaunch.clear(&SLOTS);
                    self.restore_queue(engine, queue, streams);
                } else {
                    self.keep_refused(queue, streams);
                }
            }
            // Its disk does not answer. The queue stays there, and what was added beside it shows.
            Err(_) => {
                self.show_added();
            }
        }
    }

    /// The saved queue with what the last launches could only add beside it.
    fn with_added(&mut self, queue: ResumeQueue) -> ResumeQueue {
        let joined = self.relaunch.added_before.as_ref().and_then(|added| {
            if self.relaunch.reads_page {
                queue.with_added(added)
            } else {
                queue.with_added_behind(added)
            }
        });
        if joined.is_some() {
            self.relaunch.added_before = None;
        }
        joined.unwrap_or(queue)
    }

    /// There is no saved queue to show, or not now. What was added beside one waits for Play alone.
    fn show_added(&mut self) -> DispatchResult {
        if !self.can_restore() {
            return DispatchResult::NoOp {};
        }
        let Some(added) = self.relaunch.added_before.take() else {
            return DispatchResult::NoOp {};
        };
        if let Some(profile) = &self.relaunch.profile {
            okp_core::jellyfin::learn_viewers(profile);
        }
        let unshown = self.relaunch.page_unshown;
        self.show_page(added);
        self.relaunch.page_unshown = unshown;
        DispatchResult::Applied {}
    }

    /// Show the queue around a YouTube page. Nothing opens, and YouTube is asked for nothing.
    fn show_page(&mut self, queue: ResumeQueue) {
        self.relaunch.page_unshown = false;
        let (rows, position) = (queue.unavailable_jellyfin_rows(), queue.position);
        let known = !queue.play_next_rows().is_empty();
        self.playlist.restored(queue, rows, &self.history);
        let row = self.playlist.list().current().cloned();
        self.relaunch.page = row.map(|row| (row, position));
        // A quit of an earlier version has not said which of them wait.
        if !known {
            self.playlist.films_waited();
        }
        self.authorize_rows();
    }

    /// What waits, without what the viewer has removed from the history.
    fn without_removed(
        &self,
        (profile, queue): (PathBuf, ResumeQueue),
    ) -> Option<(PathBuf, ResumeQueue)> {
        let mut gone = self.relaunch.not_kept.iter();
        let queue = gone.try_fold(queue, |queue, it| queue.without_source(it))?;
        Some((profile, queue))
    }

    /// The viewer wants these in Up Next after all.
    pub(super) fn wanted_again(&mut self, action: &PlaylistAction) {
        let PlaylistAction::Queue { sources, .. } = action else {
            return;
        };
        if self.relaunch.not_kept.is_empty() || self.history.is_private() {
            return;
        }
        for item in sources.iter().map(MediaSource::to_item) {
            self.relaunch.not_kept.retain(|it| !same_source(it, &item));
        }
    }

    /// The quit leaves the saved queue as it is, and keeps what waits for Play in this launch beside it,
    /// before what earlier ones have left there. Returns whether nothing is lost.
    fn keep_added(&mut self, waits: Option<(PathBuf, ResumeQueue)>) -> bool {
        let Some((profile, now)) = waits else {
            // The viewer has seen those of before and taken them out.
            if self.history.can_resume() {
                self.relaunch.forget_added();
            }
            return true;
        };
        let before = self.relaunch.added_before.as_ref();
        let all = before.map_or(Some(now.clone()), |before| before.with_added(&now));
        let films = now.jellyfin_refs();
        let profiles = films.iter().map(|film| &*film.profile);
        all.is_some_and(|all| all.save_added(&profile).is_ok())
            && okp_core::jellyfin::add_viewers(&profile, profiles).is_ok()
    }

    /// The library has a new policy or another account. Up Next shows its rows as they are now, and
    /// those that wait for their account are asked for again.
    fn poll_library(&mut self) {
        let now = okp_core::jellyfin::row_changes();
        if std::mem::replace(&mut self.relaunch.library, now) == now {
            return;
        }
        let page = self.relaunch.page.as_ref().map(|(row, _)| row);
        let in_front = page.is_some() && page == self.playlist.list().current();
        let open = self.machine.machine().snapshot().source.clone();
        self.playlist.library_changed(open.as_ref());
        if in_front {
            self.page_is_in_front();
            self.follow_waiting();
        }
        self.relaunch.asks_again = true;
    }

    /// The library has changed since the rows were asked for the last time, and may give out now what
    /// it refused then.
    fn ask_for_rows_again(&mut self) {
        if self.relaunch.rows.is_none()
            && !self.history.is_private()
            && (self.relaunch.waiting.is_none() || self.relaunch.shown)
            && std::mem::take(&mut self.relaunch.asks_again)
        {
            self.authorize_rows();
        }
    }

    /// What waits is the row in front, whatever address it has now.
    fn page_is_in_front(&mut self) {
        if let Some((row, _)) = &mut self.relaunch.page
            && let Some(front) = self.playlist.list().current()
            && row != front
        {
            row.clone_from(front);
        }
    }

    /// Where Play starts `row`: a film of the library has its place there, anything else in History.
    fn place_of(&self, row: &PlaylistItem) -> f64 {
        match row {
            PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url) => {
                okp_core::jellyfin::place_left(url)
            }
            _ => self.history.saved_position(row),
        }
        .unwrap_or(0.0)
    }

    /// The viewer signed out, or has changed what the library shows. The shell says so before the
    /// library knows, so that nothing of it is shown again.
    pub(super) fn library_leaves(
        &mut self,
        engine: &dyn Engine,
        change: LibraryChange,
    ) -> DispatchResult {
        use okp_core::jellyfin::{is_resume_placeholder, outlives_policy};
        let open = self.machine.machine().snapshot().source.clone();
        let private = self.history.is_private();
        let policy = change == LibraryChange::Policy;
        let left = change == LibraryChange::SignedOut;
        let stays: Vec<_> = self
            .playlist
            .list()
            .items()
            .iter()
            .filter(|row| {
                let Some(url) = row.url() else { return true };
                // One that waits for its account has nothing to lose. After a sign-out it is not
                // the viewer's any more.
                policy
                    && (self.playlist.waits(row)
                        || is_resume_placeholder(url)
                        || open.as_ref() == Some(*row) && outlives_policy(url))
                    || !left && private && is_resume_placeholder(url)
            })
            .cloned()
            .collect();
        let goes = |row: &PlaylistItem| crate::playlist::is_of_library(row) && !stays.contains(row);
        if left {
            self.relaunch.finish_checkpoint();
            self.relaunch.forget_play_asked();
        }
        if left && let Some(queue) = &mut self.relaunch.public_queue {
            queue.account_left();
            let front = queue.list().current().cloned();
            if front.is_none() {
                self.relaunch.public_queue = None;
                self.relaunch.clear(&[Slot::YouTube]);
            }
            if front.as_ref() != self.relaunch.page.as_ref().map(|(row, _)| row) {
                self.relaunch.page = front.map(|row| (row.clone(), self.place_of(&row)));
            }
        }
        if left {
            self.relaunch.rows = None; // the answer would be about the account before
        }
        if policy {
            self.playlist.hold_added();
            // An answer on its way is one from before this policy.
            if self.relaunch.rows.take().is_some() {
                self.relaunch.asks_again = true;
            }
        }
        let closes = open.as_ref().is_some_and(goes);
        let changed = if closes {
            if !policy {
                self.playlist.forget_waiting();
            }
            self.dispatch_player(engine, &Command::Close {});
            true
        } else {
            self.playlist.library_leaves(!policy, goes)
        };
        self.follow_waiting();
        // A list from before may be on its way to the shell, with its titles.
        if let Some(playlist) = self.changed_playlist() {
            self.queue.set_playlist(playlist);
        }
        if changed {
            DispatchResult::Applied {}
        } else {
            DispatchResult::NoOp {}
        }
    }

    /// The film was closed, and others that were added with Play Next wait behind it (#1827). They
    /// wait for Play as a YouTube page does: Up Next and Home show them, and a quit keeps them.
    /// Those of a private session wait until it ends, and are written nowhere.
    pub(super) fn films_wait(&mut self) {
        // What a private session itself had in front has played or gone.
        if self.relaunch.public_queue.is_none() && self.playlist.list().is_empty() {
            self.relaunch.page = None;
        }
        if self.relaunch.page.is_some() || !self.playlist.list().is_empty() {
            return;
        }
        self.playlist.show_waiting();
        self.waits_in_front();
        // They may come from before a private session, and an open that was refused.
        self.relaunch.asks_again |= self.playlist.awaits_account();
    }

    /// Checkpoint the whole public list, including rows before the cursor. Local
    /// playback stays open. Jellyfin grants expire, so keep only their identities.
    fn queue_waits_aside(&mut self) {
        if !self.playlist.is_guest()
            && self.relaunch.public_queue.is_none()
            && let Some(row) = self.playlist.list().current()
        {
            let current = self.machine.machine().snapshot();
            let active = current.source.as_ref() == Some(row);
            let keep_playing =
                active && current.status.is_active() && matches!(row, PlaylistItem::Local(_));
            let position = if active {
                self.place_before_private()
                    .or(current.time_pos)
                    .or_else(|| self.restoring_row().map(|(_, at)| at))
            } else {
                self.page_place()
            }
            .unwrap_or_else(|| self.place_of(row));
            let mut queue = self.playlist.keep_queue();
            queue.wait_for_account();
            self.relaunch.page = queue.list().current().cloned().map(|row| (row, position));
            self.relaunch.reopen_paused |= active;
            self.relaunch.public_queue = Some(queue);
            if keep_playing {
                self.relaunch.private_local = Some(PrivateLocal {
                    generation: self.source_generation,
                    return_to_history: self.history.checkpoint_public_local(row, &mut self.queue),
                });
                self.playlist
                    .remove_unavailable_matching(|row| row.url().is_some_and(waits_for_account));
                return;
            }
        }
        self.playlist.forget_waiting();
    }

    /// Put the public queue back around a decoder that never changed rows. If a
    /// private open or EOF advanced it, retire that decoder and restore paused.
    pub(super) fn restore_after_private(&mut self, engine: &dyn Engine) {
        if let Some(local) = self.relaunch.private_local.take() {
            let current = self.machine.machine().snapshot();
            if local.generation == self.source_generation
                && current.status.is_active()
                && let Some((row, position)) = self.relaunch.page.as_ref()
                && current.source.as_ref() == Some(row)
                && let Some(queue) = self.relaunch.public_queue.take()
            {
                self.relaunch.public_playhead = Some(PublicPlayhead {
                    generation: local.generation,
                    before_private: *position,
                    at_return: current.time_pos,
                });
                if local.return_to_history {
                    self.history.return_public_local(row);
                }
                self.relaunch.page = None;
                self.relaunch.reopen_paused = false;
                self.restore_public_queue(queue);
                self.authorize_rows();
                self.sync_round(engine);
                self.sync_queue_prefetch();
            } else if self.relaunch.public_queue.is_some() && current.source.is_some() {
                self.dispatch_player(engine, &Command::Close {});
            }
        }
        self.page_waits_again();
    }

    fn restore_public_queue(&mut self, queue: KeptQueue) {
        self.playlist.forget_waiting();
        self.playlist.put_back(queue, false, true);
        self.playlist.set_guest(false);
    }

    pub(super) fn place_before_private(&self) -> Option<f64> {
        self.relaunch
            .public_playhead
            .as_ref()
            .filter(|place| place.generation == self.source_generation)
            .map(|place| place.before_private)
    }

    /// Capture only the queue set aside on entry. An earlier launch's unseen queue has
    /// priority, just as at quit. Never read guest rows to build a recovery document.
    pub(super) fn private_checkpoint(&self) -> Option<QueueSave> {
        let relaunch = &self.relaunch;
        if !relaunch.closes_on_private_switch || relaunch.has_unshown() {
            return None;
        }
        relaunch.public_queue.as_ref()?;
        let (profile, queue) = self.without_removed(self.capture_page()?)?;
        Some(QueueSave {
            profile,
            queue,
            waits: !relaunch.reopen_paused,
            joined: relaunch.added_before.is_none(),
            generation: relaunch.generation,
            timeout: relaunch.quit_save_timeout,
        })
    }

    /// The queue is back. Only a previously open row starts paused, after its account
    /// has supplied a fresh address. A YouTube page still needs an explicit Play.
    fn reopen_after_private(&mut self, engine: &dyn Engine) {
        if !self.relaunch.reopen_paused
            || self.history.is_private()
            || self.relaunch.public_queue.is_some()
            || self.playlist.is_guest()
        {
            return;
        }
        let Some((row, position)) = self.relaunch.page.clone() else {
            self.relaunch.reopen_paused = false;
            return;
        };
        if row
            .url()
            .is_some_and(okp_core::jellyfin::is_resume_placeholder)
        {
            return;
        }
        self.relaunch.reopen_paused = false;
        if self.machine.machine().snapshot().source.is_some()
            || self.playlist.list().current() != Some(&row)
            || row.url().is_some_and(|url| {
                okp_core::jellyfin::is_unavailable_playlist_stream(url)
                    || okp_core::youtube_open::is_youtube_url(url)
            })
        {
            return;
        }
        if self.open_paused(engine, row, position) {
            self.relaunch.page = None;
        }
    }

    /// A private session begins, and something is open. What plays may stay or close: the films of Play
    /// Next behind it wait for the end of that session, and then for Play. Some may wait already, from
    /// an earlier private session that what plays has outlasted.
    fn films_wait_aside(&mut self) {
        // The saved queue that waits for its account has them, and it stays on the disk.
        if self.relaunch.waiting.is_some() {
            return;
        }
        let open = self.machine.machine().snapshot().source.clone();
        let Some((front, films)) = self.playlist.set_films_aside(open.as_ref()) else {
            return;
        };
        let place = self.place_of(&front);
        let first = films.list().current().cloned();
        let queue = if let Some(mut queue) = self.relaunch.public_queue.take() {
            queue.add_first(films.films());
            queue
        } else {
            films
        };
        if queue.list().current() == first.as_ref() {
            self.relaunch.page = first.map(|row| (row, place));
        }
        self.relaunch.public_queue = Some(queue);
    }

    /// The file that played, or that waited in front, is in the Trash. `next`: the film of Play Next whose
    /// turn it was. It waits for Play, with the rest of Up Next around it.
    pub(super) fn waits_after_trash(&mut self, next: Option<PlaylistItem>) {
        let list = self.playlist.list();
        if self.relaunch.public_queue.is_some()
            || self.playlist.is_opening()
            || self.machine.machine().snapshot().source.is_some()
            || list.current().is_some()
        {
            return;
        }
        let waited = self.relaunch.page.is_some();
        let first = next.or_else(|| list.items().first().filter(|_| waited).cloned());
        if let Some(first) = first {
            self.playlist.stand_at(&first);
            self.waits_in_front();
        } else if waited {
            self.follow_waiting();
        }
    }

    /// Nothing is open, and what is in front waits for Play.
    fn waits_in_front(&mut self) {
        if let Some(first) = self.playlist.list().current().cloned() {
            let place = self.place_of(&first);
            self.relaunch.page = Some((first, place));
            self.relaunch.forget_play_asked(); // that was for another one
            self.playlist.set_guest(self.history.is_private());
        }
    }

    /// The private session is over, and so are the films that it left waiting.
    fn private_films_end(&mut self) {
        if self.relaunch.closes_on_private_switch {
            // A folder picked in private must not open over the returning public queue.
            self.playlist.stop_reading();
        }
        let open = self.machine.machine().snapshot().source.clone();
        if self.playlist.is_guest()
            && self.relaunch.page.is_some()
            && self.relaunch.public_queue.is_none()
        {
            self.relaunch.page = None;
            if open.is_none() && !self.playlist.is_opening() {
                self.playlist.forget_waiting();
                return;
            }
        }
        // What was opened there stays a guest until something is opened in public. The rows of a saved
        // queue that waits for its account are from before.
        if self.relaunch.waiting.is_none() {
            self.playlist.private_films_leave(open.as_ref());
        }
    }

    /// The viewer has added a film again that was put aside for a private session. It waits once, and
    /// when it has played, no copy of it is left.
    pub(super) fn added_again(&mut self) {
        if self.history.is_private() {
            return;
        }
        let Some(queue) = &mut self.relaunch.public_queue else {
            return;
        };
        if !queue.forget_films(&self.playlist.films_named()) {
            self.relaunch.public_queue = None;
            self.relaunch.page = None;
            self.relaunch.clear_page();
            return;
        }
        let front = queue.list().current().cloned();
        if front.as_ref() != self.relaunch.page.as_ref().map(|(row, _)| row) {
            self.relaunch.page = front.map(|row| (row.clone(), self.place_of(&row)));
        }
    }

    /// Play Next for a film of the library while nothing is open, or only such films wait. The last one
    /// that was added is the first to play, as it is behind a film.
    pub(super) fn films_wait_first(&mut self, action: &PlaylistAction) -> bool {
        let PlaylistAction::Queue {
            sources,
            mode: QueueMode::PlayNext,
        } = action
        else {
            return false;
        };
        let open = self.machine.machine().snapshot().source.is_some();
        // What waited before a private session keeps its place until that is over.
        let kept = self.relaunch.public_queue.is_some();
        if kept || open || self.playlist.is_opening() {
            return false;
        }
        if !self.playlist.takes_films_first() {
            return false; // a page or a file waits, and they go behind it
        }
        let fresh = self.playlist.list().is_empty();
        let waits = self.playlist.wait_first(sources);
        if waits {
            // A new queue is not the one that was forgotten.
            if fresh && !self.history.is_private() {
                self.relaunch.forgotten = false;
            }
            self.waits_in_front();
        }
        waits
    }

    /// The viewer took out what was in front, or the library did.
    pub(super) fn follow_waiting(&mut self) {
        let Some((row, _)) = &self.relaunch.page else {
            return;
        };
        let open = self.machine.machine().snapshot().source.is_some();
        let first = self.playlist.list().current();
        if open
            || self.playlist.is_opening()
            || self.relaunch.public_queue.is_some()
            || first == Some(row)
        {
            return;
        }
        if first.is_some() {
            self.waits_in_front();
        } else {
            self.relaunch.page = None;
            if !self.history.is_private() {
                self.relaunch.clear_page();
            }
        }
    }

    /// Take out the row that waits for Play. Another one that is current plays, and stays.
    pub(super) fn removes_front(&mut self, action: &PlaylistAction) -> bool {
        matches!(action, PlaylistAction::Remove { index }
            if self.playlist.list().current_index() == Some(*index))
            && self.waiting_row().is_some()
            && self.playlist.remove_front()
    }

    /// Once the page plays, its queue is one like any other.
    fn poll_page(&mut self) {
        let core = self.machine.machine();
        let plays = matches!(
            core.status(),
            PlaybackStatus::Playing | PlaybackStatus::Paused
        );
        let to_the_end = core.status() == PlaybackStatus::Ended
            && core.snapshot().end_reason == Some(CoreEndReason::Eof);
        if (plays || to_the_end)
            && let Some(source) = &core.snapshot().source
        {
            self.playlist.played(source);
        }
        // What a private session plays of it leaves the place of before.
        let public = !self.history.is_private() && !self.playlist.is_guest();
        if let Some((row, _)) = &self.relaunch.page
            && plays
            && public
            && core.snapshot().source.as_ref() == Some(row)
        {
            // A saved queue that was not shown is replaced, as by any other open.
            self.relaunch.discard_queue();
        }
    }

    /// The YouTube video that played before an update came back as a page that waits for Play. It goes on
    /// as by the viewer's own Play, and YouTube is asked once. The minute from the press is for this
    /// decision, and not for how long the address takes.
    fn play_on_from_page(&mut self, engine: &dyn Engine) {
        if self.relaunch.play_on.is_none() {
            return;
        }
        let Some(place) = self.page_to_play(&Command::TogglePause {}) else {
            return;
        };
        // A film of the library opens by itself when its server answers: then `poll_restoring` decides.
        let front = self.playlist.list().current();
        if front.is_none_or(crate::playlist::is_of_library) {
            return;
        }
        let (Some(play_on), Some(front)) = (
            self.relaunch.play_on.take(),
            self.playlist.list().current().cloned(),
        ) else {
            return;
        };
        // Nothing is open, so only History can say where its end is.
        let duration = self.history.duration_of(&front);
        if !self.history.is_private()
            && play_on.goes_on(
                std::time::SystemTime::now(),
                (&front, place),
                Some(&front),
                place,
                duration,
            )
        {
            let _ = self.play_page(engine, place);
            self.relaunch.went_on = Some(self.user_open_serial);
        }
    }

    /// The address of a page that went on by itself is looked up. The viewer has not asked for this
    /// film, so Pause takes it back. During a lookup of their own there is nothing to pause.
    pub(super) fn pauses_before_it_plays(&self) -> bool {
        let machine = self.machine.machine();
        self.relaunch.went_on == Some(self.user_open_serial)
            && machine.status() == PlaybackStatus::Opening
            && self
                .relaunch
                .page
                .as_ref()
                .is_some_and(|(row, _)| machine.snapshot().source.as_ref() == Some(row))
    }

    /// Pause in that time: the film waits for Play again.
    pub(super) fn pause_before_it_plays(&mut self, engine: &dyn Engine) -> Option<DispatchResult> {
        if self.pauses_before_it_plays() {
            self.cancel_page(engine)
        } else {
            None
        }
    }

    /// The film that came back has loaded, and the engine says where it is.
    fn poll_restoring(&mut self, engine: &dyn Engine) {
        let core = self.machine.machine();
        if core.status().is_active()
            && core.status() != PlaybackStatus::Opening
            && let Some(at) = core.snapshot().time_pos
        {
            let duration = core.snapshot().duration;
            // The decision needs the length, and Play the engine to have arrived at the place. Both
            // come from the engine; when they do not come in time the film stays paused.
            let arrived = self.presented_generation == Some(self.source_generation);
            if (duration.is_none() || !arrived)
                && let Some(play_on) = &self.relaunch.play_on
                && play_on.in_time(std::time::SystemTime::now())
            {
                return;
            }
            let paused = core.status() == PlaybackStatus::Paused;
            let restored = self.relaunch.restoring.take();
            if let (Some(play_on), Some((row, place))) = (self.relaunch.play_on.take(), restored)
                && paused
                && arrived
                && !self.history.is_private()
                && play_on.goes_on(
                    std::time::SystemTime::now(),
                    (&row, place),
                    self.playlist.list().current(),
                    at,
                    duration,
                )
            {
                self.forward(engine, &Command::SetPaused { paused: false });
            }
        }
    }

    /// The page waits again, with Up Next as a private session found it, once nothing of that
    /// session is open or being read. What the session added goes.
    pub(super) fn page_waits_again(&mut self) {
        if self.relaunch.page.is_none() {
            self.relaunch.public_queue = None;
        }
        let private = self.history.is_private();
        // Up Next may have stood on another row than the page, one that could not play.
        let kept = self.relaunch.public_queue.as_ref();
        let shown = kept.is_none_or(|kept| kept.list().current() == self.playlist.list().current());
        if self.machine.machine().snapshot().source.is_some()
            || self.playlist.is_opening()
            || private && (shown || self.relaunch.closes_on_private_switch)
        {
            return;
        }
        let queue = if private {
            self.relaunch.public_queue.clone()
        } else {
            self.relaunch.public_queue.take()
        };
        if let Some(queue) = queue {
            if self.relaunch.closes_on_private_switch {
                self.restore_public_queue(queue);
            } else {
                self.playlist.put_back(queue, private, false);
                self.playlist.set_guest(private);
            }
            if !private {
                let page = self.relaunch.page.as_ref().map(|(row, _)| row);
                if page != self.playlist.list().current() {
                    self.waits_in_front(); // a film that was added since
                }
                self.authorize_rows();
            }
        } else if !private && self.playlist.list().is_empty() {
            // The saved queue was still being read. It shows now.
            self.playlist.set_guest(false);
        }
    }

    /// The viewer took back the open of the page before it played. It waits as before.
    pub(super) fn cancel_page(&mut self, engine: &dyn Engine) -> Option<DispatchResult> {
        let (row, _) = self.relaunch.page.as_ref()?;
        if self.machine.machine().snapshot().source.as_ref() != Some(row) {
            return None;
        }
        self.user_open_serial = self.user_open_serial.wrapping_add(1);
        let result = self.forward(engine, &Command::Close {});
        self.sync_url_privacy_with_engine(engine);
        Some(result)
    }

    /// Where Play starts the page that waits, in whole seconds, for the shell to show.
    pub(super) fn waiting_at(&self) -> Option<u64> {
        let place = self.page_to_play(&Command::TogglePause {})?;
        Some(place.max(0.0) as u64)
    }

    /// The page that waits with nothing open. Up Next goes on behind it, as behind what plays.
    pub(super) fn waiting_row(&self) -> Option<PlaylistItem> {
        self.waiting_at()?;
        let open = self.machine.machine().snapshot().source.is_some();
        self.playlist.list().current().filter(|_| !open).cloned()
    }

    pub(super) fn playlist_state(&self) -> PlaylistState {
        let waiting_at = self.waiting_at();
        PlaylistState {
            waiting_at,
            play_asked: waiting_at.is_some() && self.relaunch.play_asked.is_some(),
            ..self.playlist.state()
        }
    }

    /// The playlist for the shell, if it changed, or if its page began or ceased to wait.
    pub(super) fn changed_playlist(&mut self) -> Option<PlaylistState> {
        let waiting_at = self.waiting_at();
        let play_asked = waiting_at.is_some() && self.relaunch.play_asked.is_some();
        let changed = self.playlist.take_changed();
        if changed.is_some() && self.relaunch.public_queue.is_none() {
            // Closed, replaced or taken out by the shell, as at a sign-out.
            let rows = self.playlist.list().items();
            let films = &mut self.relaunch.films;
            films.retain(|url, _| {
                rows.iter()
                    .any(|row| matches!(row, PlaylistItem::Url(it) if it == url))
            });
        }
        if changed.is_none() && (waiting_at, play_asked) == self.relaunch.announced {
            return None;
        }
        self.relaunch.announced = (waiting_at, play_asked);
        Some(PlaylistState {
            waiting_at,
            play_asked,
            ..changed.unwrap_or_else(|| self.playlist.state())
        })
    }

    /// Whether `command` starts the page that waits, and where: Play with nothing open, its row
    /// in Up Next, or its card in History and Continue Watching. The card would otherwise
    /// replace the queue by that one page, also while the page is looked up already.
    pub(super) fn page_to_play(&self, command: &Command) -> Option<f64> {
        if self.relaunch.closes_on_private_switch && self.relaunch.public_queue.is_some() {
            return None;
        }
        let (row, place) = self.relaunch.page.as_ref()?;
        let list = self.playlist.list();
        let machine = self.machine.machine();
        let looked_up = machine.status() == PlaybackStatus::Opening;
        if list.current() != Some(row)
            || looked_up && machine.snapshot().source.as_ref() != Some(row)
            || !looked_up && machine.status().is_active()
        {
            return None;
        }
        let is_page = |source: &MediaSource| same_source(row, &source.to_item());
        match command {
            Command::SetPaused { paused: false } | Command::TogglePause {} => {
                (!looked_up).then_some(*place)
            }
            Command::Playlist {
                action: PlaylistAction::Jump { index },
            } => (list.current_index() == Some(*index)).then_some(*place),
            Command::Open {
                source,
                resume_from,
                ..
            }
            | Command::History {
                action:
                    HistoryAction::Open {
                        source,
                        resume_from,
                    },
            } => is_page(source).then(|| {
                // As for any open: the caller's second, then the address's, then the kept one.
                let named = okp_core::url_start::split_start_time(&source.location).start;
                resume_from.or(named).unwrap_or(*place)
            }),
            _ => None,
        }
    }

    /// Play for the whole queue. The films in front that may not be shown now are passed over, and they
    /// go on waiting.
    pub(super) fn play_waiting(&mut self, engine: &dyn Engine, position: f64) -> DispatchResult {
        use crate::playlist::is_refused;
        let list = self.playlist.list();
        if !list.current().is_some_and(is_refused) {
            return self.play_page(engine, position);
        }
        let ahead = list.upcoming_indexes().iter().copied();
        let mut passed = 1;
        let next = ahead
            .inspect(|_| passed += 1)
            .find(|index| list.get(*index).is_some_and(|row| !is_refused(row)));
        let Some(open) = next.and_then(|index| self.playlist.jump(index)) else {
            return self.play_page(engine, position); // it says why it does not open
        };
        if waits_for_own_account(open.item()) {
            return self.goes_on_waiting(); // with the page in front, which is refused
        }
        let place = self.place_of(open.item());
        self.relaunch.page = Some((open.item().clone(), place));
        self.user_open_serial = self.user_open_serial.wrapping_add(1);
        let result = self.open_planned(engine, open.starting_at(place), false);
        self.queue.push(Event::Notice {
            text: if passed == 2 {
                "Skipped a title that is not available".to_owned()
            } else {
                format!("Skipped {} titles that are not available", passed - 1)
            },
        });
        result
    }

    pub(super) fn play_page(&mut self, engine: &dyn Engine, position: f64) -> DispatchResult {
        let index = self.playlist.list().current_index();
        let Some(open) = index.and_then(|index| self.playlist.jump(index)) else {
            return DispatchResult::NoOp {};
        };
        if self.keeps_waiting(open.item()) {
            if self.relaunch.page.is_some() {
                self.relaunch.play_asked = Some(PlayAsked {
                    until: Instant::now() + PLAY_ASKED_FOR,
                    serial: self.user_open_serial,
                });
            }
            return self.goes_on_waiting();
        }
        self.relaunch.forget_play_asked();
        self.user_open_serial = self.user_open_serial.wrapping_add(1);
        // A film of the library has its place in the library, not in the queue.
        let place = match open.item() {
            PlaylistItem::Url(url) if self.playlist.waits(open.item()) => {
                okp_core::jellyfin::place_left(url).unwrap_or(position)
            }
            _ => position,
        };
        let result = self.open_planned(engine, open.starting_at(place), false);
        // A pause outlives the media it was asked for, and this is Play.
        if matches!(result, DispatchResult::Accepted { .. }) && self.observed_paused == Some(true) {
            let _ = engine.forward(&Command::SetPaused { paused: false }, 0);
        }
        result
    }

    /// The page has its address now, and Play was pressed before that: it plays, without another press.
    fn play_what_was_asked(&mut self, engine: &dyn Engine) {
        let Some(asked) = &self.relaunch.play_asked else {
            return;
        };
        let stands = asked.serial == self.user_open_serial
            && Instant::now() < asked.until
            && !self.history.is_private();
        // Nothing else is open or being opened, and the page is in front.
        let place = self.page_to_play(&Command::TogglePause {});
        let Some(place) = place.filter(|_| stands) else {
            self.relaunch.forget_play_asked();
            return;
        };
        let front = self.playlist.list().current();
        if front.is_some_and(waits_for_own_account) {
            return;
        }
        let refused = front.is_none_or(crate::playlist::is_refused);
        self.relaunch.forget_play_asked();
        if !refused {
            self.play_page(engine, place);
        }
    }

    /// Whether `row` cannot open yet, while the film in front waits for the same: the server has not
    /// answered, or its account is not signed in. An open would fail for sure, and take the place and
    /// the queue with it. The film opens when the rows get their addresses, which are asked for again.
    pub(super) fn keeps_waiting(&self, row: &PlaylistItem) -> bool {
        let page = self.relaunch.page.as_ref();
        let front_waits = page.is_some_and(|(page, _)| waits_for_own_account(page));
        (front_waits || self.relaunch.waiting.is_some()) && waits_for_own_account(row)
    }

    /// The answer to Play then: nothing changes, and the rows are asked for again.
    pub(super) fn goes_on_waiting(&mut self) -> DispatchResult {
        self.relaunch.asks_again = true;
        self.queue.push(Event::Notice {
            text: "This Jellyfin title waits for its sign-in and server".to_owned(),
        });
        DispatchResult::NoOp {}
    }

    pub(super) fn page_place(&self) -> Option<f64> {
        self.relaunch.page.as_ref().map(|(_, place)| *place)
    }

    /// History forgot the place of the page, which was `before`. A lookup that is to open it
    /// there starts again.
    pub(super) fn page_starts_over(&mut self, engine: &dyn Engine, before: Option<f64>) {
        let Some((row, place)) = self.relaunch.page.clone() else {
            return;
        };
        let machine = self.machine.machine();
        if before == Some(place)
            || machine.status() != PlaybackStatus::Opening
            || machine.snapshot().source.as_ref() != Some(&row)
        {
            return;
        }
        let marks = self.history.store().marks(&row);
        let by_itself = self.relaunch.went_on == Some(self.user_open_serial);
        self.play_page(engine, place);
        if by_itself {
            self.relaunch.went_on = Some(self.user_open_serial);
        }
        // The viewer did not choose the video again.
        self.history.restore_marks(&row, marks);
    }

    /// The queue of a page that did not play in this run, for the next one.
    fn capture_page(&self) -> Option<(PathBuf, ResumeQueue)> {
        let (row, position) = self.relaunch.page.as_ref()?;
        // Nothing of a private session is in the queue kept from before it.
        let aside = self.relaunch.public_queue.clone().map(|mut queue| {
            // They were added after that session, and before the end of what plays.
            if !self.relaunch.closes_on_private_switch
                && self.history.can_resume()
                && queue.list().current() == Some(row)
            {
                queue.add_first(self.playlist.films_to_keep());
            }
            queue
        });
        let (list, added, resumes) = match &aside {
            Some(queue) => (
                queue.list(),
                queue.added(),
                self.history.resumes_public_media(),
            ),
            None => (
                self.playlist.list(),
                self.playlist.added(),
                self.history.can_resume() && !self.playlist.is_guest(),
            ),
        };
        let front = list.current()?;
        let kept = self.relaunch.public_queue.as_ref().map(KeptQueue::list);
        let in_front = kept.unwrap_or(list).current() == Some(row);
        if !resumes || self.relaunch.forgotten || !in_front {
            return None;
        }
        let position = if front == row {
            *position
        } else {
            self.place_of(front)
        };
        Some((
            self.relaunch.profile.clone()?,
            self.capture_as(list, added, |named| {
                ResumeQueue::capture_for_play(named, position)
            })?,
        ))
    }

    /// Films of Play Next are all that a quit can keep: what plays is from a private session that is over,
    /// or the next queue is still being read.
    fn capture_films(&self) -> Option<(PathBuf, ResumeQueue)> {
        if !self.history.can_resume() || self.relaunch.forgotten {
            return None;
        }
        let queue = self.playlist.keep_films()?;
        let front = queue.list().current()?;
        let place = self.place_of(front);
        Some((
            self.relaunch.profile.clone()?,
            self.capture_as(queue.list(), queue.added(), |named| {
                ResumeQueue::capture_for_play(named, place)
            })?,
        ))
    }

    /// Something else opens, see [`Relaunch::replaced`]. In public the films that were put aside for a
    /// private session follow it, as they would have without that session.
    pub(super) fn replaced(&mut self, public: bool) {
        if public && let Some(queue) = &self.relaunch.public_queue {
            self.playlist.join_aside(queue);
        }
        self.relaunch.replaced(public);
    }

    /// The same when it has opened already.
    pub(super) fn has_replaced(&mut self, public: bool) {
        let aside = public && self.relaunch.public_queue.is_some();
        self.replaced(public);
        if aside {
            self.playlist.films_follow_front();
            self.relaunch.asks_again |= self.playlist.awaits_account();
        }
    }

    /// An unavailable current row starts nothing, and no other row starts in
    /// its place. Offer the rows that can play in Up Next, and keep the saved
    /// queue for a launch that can authorize it.
    fn keep_refused(&mut self, queue: ResumeQueue, streams: Vec<String>) {
        let playable = queue.entries.len() > streams.len()
            || streams
                .iter()
                .any(|url| !okp_core::jellyfin::is_unavailable_playlist_stream(url));
        self.relaunch.waiting = Some(queue.clone());
        if playable {
            self.relaunch.shown = true;
            self.playlist.restored(queue, streams, &self.history);
        }
    }

    /// Ask the authorizer about the waiting queue, if one is installed. With
    /// `put_back`, first write the claimed document again, before any network
    /// access, so a crash meanwhile keeps it.
    fn authorize_waiting(&mut self, put_back: bool) {
        let (Some(signal), Some(queue)) =
            (self.relaunch.signal.clone(), self.relaunch.waiting.clone())
        else {
            return;
        };
        let put_back = self.relaunch.put_back().filter(|_| put_back);
        let ask = self
            .relaunch
            .authorizer
            .clone()
            .map(|authorizer| (authorizer, self.relaunch.start_read()));
        let result = thread::Builder::new()
            .name("queue-resume-auth".into())
            .spawn(move || {
                if let Some(put_back) = put_back {
                    put_back();
                }
                if let Some((authorizer, send)) = ask {
                    // Not when all of it belongs to another account.
                    let streams = authorize(&authorizer, &queue.jellyfin_refs()).filter(|all| {
                        all.is_empty() || !all.iter().all(|it| waits_for_account(it))
                    });
                    let _ = send.send(Read::Authorized(streams));
                    signal.notify();
                }
            });
        if result.is_err() {
            self.relaunch.pending = None;
        }
    }

    /// Authorize restored rows that are still unavailable, without touching
    /// what plays.
    fn authorize_rows(&mut self) {
        let (Some(authorizer), Some(signal)) = (
            self.relaunch.authorizer.clone(),
            self.relaunch.signal.clone(),
        ) else {
            return;
        };
        let (rows, refs): (Vec<_>, Vec<_>) = queue_resume::unauthorized_rows(self.playlist.list())
            .into_iter()
            .unzip();
        if refs.is_empty() || !self.history.can_resume() {
            return;
        }
        let added = self.playlist.added();
        let chosen: Vec<_> = rows
            .iter()
            .map(|row| added.get(row.url()?)?.tracks.clone())
            .collect();
        let (send, receive) = mpsc::channel();
        let result = thread::Builder::new()
            .name("queue-rows-auth".into())
            .spawn(move || {
                if let Some(streams) = authorize(&authorizer, &refs) {
                    for (stream, tracks) in streams.iter().zip(&chosen) {
                        if let Some(tracks) = tracks {
                            okp_core::jellyfin::choose_row_tracks(stream, tracks);
                        }
                    }
                    let _ = send.send(rows.into_iter().zip(streams).collect());
                }
                drop(send);
                signal.notify();
            });
        self.relaunch.rows = result.is_ok().then_some(receive);
    }

    fn poll_authorized_rows(&mut self) {
        let Some(rows) = &self.relaunch.rows else {
            return;
        };
        let result = rows.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        self.relaunch.rows = None;
        // Replace every row, also with a stream the server cannot offer now:
        // that one can be retried. A row left behind would be asked for alone
        // next time, and its new grant would revoke the ones in use.
        let mut of_others = Vec::new();
        for (row, stream) in result.unwrap_or_default() {
            if waits_for_account(&stream) {
                if okp_core::jellyfin::is_row_of_another_viewer(&stream) {
                    of_others.push(row);
                }
                continue;
            }
            // A policy has ended it since it was given out.
            if self.playlist.is_added(&row) && okp_core::jellyfin::resume_pin(&stream).is_none() {
                self.relaunch.asks_again = true;
                continue;
            }
            let stream = PlaylistItem::Url(stream);
            if let Some((page, _)) = &mut self.relaunch.page
                && *page == row
            {
                *page = stream.clone();
            }
            self.playlist.authorized_row(&row, stream);
        }
        // Another viewer has signed in. What waited for the one before ends with that, as at a sign-out.
        // A row of an ordinary queue stays, and says that it needs its account.
        let waited = self.relaunch.page.is_some();
        of_others.retain(|row| waited || self.playlist.waits(row));
        if !of_others.is_empty() {
            let goes = |row: &PlaylistItem| of_others.contains(row);
            self.playlist.library_leaves(false, goes);
            self.follow_waiting();
        }
    }

    fn restore_queue(&mut self, engine: &dyn Engine, queue: ResumeQueue, streams: Vec<String>) {
        let Some(current) = queue.current_source(&streams) else {
            return;
        };
        if self.open_paused(engine, current, queue.position) {
            self.playlist.restored(queue, streams, &self.history);
        }
    }

    fn open_paused(&mut self, engine: &dyn Engine, current: PlaylistItem, position: f64) -> bool {
        let command = Command::Open {
            source: MediaSource::from_item(&current),
            resume_from: Some(position),
            audio_track: None,
            subtitle_track: None,
        };
        let result = self.forward_load(
            engine,
            &command,
            HistoryOpenIntent::Automatic,
            None,
            true,
            None,
        );
        if matches!(result, DispatchResult::Accepted { .. }) {
            self.relaunch.restoring = Some((current, position));
            self.history.defer_restored_open();
            return true;
        }
        false
    }

    /// A film of the library was opened, and its address still says which one it is.
    pub(super) fn opened_film(&mut self, source: &MediaSource) {
        if let PlaylistItem::Url(url) = source.to_item()
            && !self.history.is_private()
            && let Some((profile, item, edition)) = okp_core::jellyfin::resume_pin(&url)
        {
            let film = queue_resume::JellyfinRef {
                profile,
                item,
                edition,
            };
            self.relaunch.films.insert(url, film);
        }
    }

    /// `list` for the next launch: a film whose address says nothing any more waits for its account
    /// there, as every title of the library does. A film of Play Next that nobody can name goes alone,
    /// and not the whole queue with it. Also the places in it of those that have not played.
    fn named(
        &self,
        list: &okp_core::playlist::Playlist,
        added: &AddedRows,
    ) -> (okp_core::playlist::Playlist, Vec<usize>) {
        let mut named = list.clone();
        let mut nameless = Vec::new();
        for row in list.items() {
            let Some(url) = row
                .url()
                .filter(|url| okp_core::jellyfin::is_direct_play(url))
            else {
                continue;
            };
            if okp_core::jellyfin::resume_pin(url).is_some() {
                continue;
            }
            let mark = added.get(url);
            let film = mark.and_then(|mark| mark.saved.as_ref());
            if let Some(film) = film.or_else(|| self.relaunch.films.get(url)) {
                named.replace_item(row, PlaylistItem::Url(film.unavailable_row()));
            } else if mark.is_some() {
                nameless.push(row);
            }
        }
        if !nameless.is_empty() {
            named.remove_unavailable_matching(|row| nameless.contains(&row));
        }
        // The rows of `named` are these, in the same order.
        let rows = list.items().iter().filter(|row| !nameless.contains(row));
        let waits = |row: &PlaylistItem| Some(added.get(row.url()?)?.waits());
        let waiting = rows.enumerate().filter(|(_, row)| waits(row) == Some(true));
        let waiting = waiting.map(|(index, _)| index).collect();
        (named, waiting)
    }

    fn capture_named(
        &self,
        list: &okp_core::playlist::Playlist,
        position: f64,
    ) -> Option<ResumeQueue> {
        self.capture_as(list, self.playlist.added(), |named| {
            // Nor does one open whose server was away when the viewer pressed Retry.
            let away = matches!(named.current(), Some(PlaylistItem::Url(url))
                if okp_core::jellyfin::is_unavailable_playlist_stream(url));
            if named.current() == list.current() && !away {
                ResumeQueue::capture(named, position)
            } else {
                // What plays is a film that now waits like a title that did not open.
                ResumeQueue::capture_waiting(named, position)
            }
        })
    }

    /// The queue that `capture` makes of [`Self::named`], which knows its films of Play Next.
    fn capture_as(
        &self,
        list: &okp_core::playlist::Playlist,
        added: &AddedRows,
        capture: impl FnOnce(&okp_core::playlist::Playlist) -> Option<ResumeQueue>,
    ) -> Option<ResumeQueue> {
        let (named, waiting) = self.named(list, added);
        Some(capture(&named)?.with_play_next(&waiting))
    }

    fn capture_queue(&self, engine: &dyn Engine) -> Option<(PathBuf, ResumeQueue)> {
        let player = self.machine.machine();
        let current = player.snapshot();
        let list = self.playlist.list();
        // A partial copy that ran out goes on with an open of the same page. For the
        // viewer it never stopped: its place is the one that open was asked for.
        let playing = match player.status() {
            PlaybackStatus::Opening => self.continues_playback,
            status => status.is_active(),
        };
        // The engine drops the position of a copy that ran out before it reports the end.
        // Nor does it know the place while another stream takes over from a broken one.
        // While a seek waits for a server that has gone the clock is at a target nobody will reach.
        let position = self
            .place_before_private()
            .or_else(|| {
                current
                    .time_pos
                    .map(|at| engine.place_before_seek().unwrap_or(at))
            })
            .or(self.pending_guest_resume)
            .or_else(|| self.playing_partial().and(self.last_vod_position));
        if !self.history.can_resume()
            || self.relaunch.forgotten
            || self.playlist.is_guest()
            || !playing
            || self.playlist.is_opening()
            || current.source.as_ref() != list.current()
        {
            return None;
        }
        // A live broadcast has a position that means nothing the next time.
        // A page that goes on from a copy has no length for a moment either.
        let from_copy = self.continues_playback
            || self.playing_partial().is_some()
            || self.pending_guest_resume.is_some();
        let live = self.resolved_is_live
            || (!from_copy && current.duration.is_none_or(|length| length <= 0.0));
        let queue = self.capture_named(list, position?)?;
        let position = if live && queue.current_is_youtube() {
            0.0
        } else {
            queue.position
        };
        Some((
            self.relaunch.profile.clone()?,
            ResumeQueue { position, ..queue },
        ))
    }

    /// A film or address failed, and Up Next stays around its card. A quit keeps that queue, also
    /// after Retry, as it keeps one that came back. A YouTube page has a document of its own.
    pub(super) fn keep_failed_row(&mut self) {
        let list = self.playlist.list();
        let Some(row) = list.current().cloned() else {
            return;
        };
        let page =
            matches!(&row, PlaylistItem::Url(url) if okp_core::youtube_open::is_youtube_url(url));
        // It waited for Play and did not come to play: it goes on waiting, and opens nothing by itself.
        let waits = matches!(&self.relaunch.page, Some((waiting, _)) if *waiting == row);
        if !self.end_failed
            || page
            || waits
            || self.history.is_private()
            || self.playlist.is_guest()
            || self.machine.machine().snapshot().source.as_ref() != Some(&row)
            || self.restoring_row().is_some()
        {
            return;
        }
        // Not a guess of 0: the next launch would write that over the place in History.
        let place = self
            .failed_at
            .filter(|place| place.is_finite() && *place > 0.0)
            .or_else(|| self.history.saved_position(&row));
        self.relaunch.restoring = Some((row, place.unwrap_or(0.0)));
    }

    /// The entries of these files are gone from History, and the place of the one that failed with
    /// them. One on a drive that is away keeps its entry.
    pub(super) fn missing_removed(&mut self, sources: &[MediaSource]) {
        if let Some((row, place)) = &mut self.relaunch.restoring
            && sources.iter().any(|it| same_source(row, &it.to_item()))
        {
            *place = self.history.saved_position(row).unwrap_or(0.0);
        }
    }

    /// The queue whose film has not loaded yet, could not be opened or broke off.
    fn capture_restoring(&self) -> Option<(PathBuf, ResumeQueue)> {
        let (row, position) = self.relaunch.restoring.as_ref()?;
        let list = self.playlist.list();
        if !self.history.can_resume()
            || self.relaunch.forgotten
            || self.playlist.is_guest()
            || self.playlist.is_opening()
            || list.current() != Some(row)
            || self.machine.machine().snapshot().source.as_ref() != Some(row)
        {
            return None;
        }
        Some((
            self.relaunch.profile.clone()?,
            self.capture_named(list, *position)?,
        ))
    }

    /// The queue around a YouTube page that is looked up, connects again or failed. It waits
    /// for Play in the next launch, at the place it was to open at.
    fn capture_unopened_page(&self) -> Option<(PathBuf, ResumeQueue)> {
        let player = self.machine.machine();
        let current = player.snapshot();
        let list = self.playlist.list();
        let unopened = match player.status() {
            PlaybackStatus::Opening => true,
            PlaybackStatus::Ended => current.end_reason == Some(CoreEndReason::Error),
            _ => false,
        };
        if !unopened
            || !self.history.can_resume()
            || self.relaunch.forgotten
            || self.playlist.is_guest()
            || self.playlist.is_opening()
            || current.source.as_ref() != list.current()
        {
            return None;
        }
        let place = if self.end_failed {
            self.failed_at
        } else if self.resolved_is_live {
            Some(0.0)
        } else {
            current
                .time_pos
                .or(self.last_vod_position)
                .or(self.resolved_resume_from)
        };
        // Not a guess of 0: Play would write that over the place in History.
        let place = place.or_else(|| self.history.saved_position(list.current()?));
        let queue = self
            .capture_as(list, self.playlist.added(), |named| {
                ResumeQueue::capture_waiting(named, place.unwrap_or(0.0))
            })
            .filter(ResumeQueue::current_is_youtube)?;
        Some((self.relaunch.profile.clone()?, queue))
    }
}

/// Whether both are the same video or file, however its address is written.
fn same_source(row: &PlaylistItem, other: &PlaylistItem) -> bool {
    let alone = okp_core::playlist::Playlist::from_items(vec![row.clone()], None, false);
    queue_resume::contains_source(&alone, other)
}

/// Where this shell keeps a queue. One that waits for its Jellyfin account goes into the shared
/// document, as ever: every version of this shell puts it back.
fn slot(queue: &ResumeQueue) -> Slot {
    if queue.current_is_youtube() {
        Slot::YouTube
    } else {
        Slot::Shared
    }
}

pub(super) struct QueueSave {
    profile: PathBuf,
    queue: ResumeQueue,
    waits: bool,
    joined: bool,
    generation: u64,
    timeout: Duration,
}

impl Session {
    /// Separate audio decoder, same privacy and history boundaries as the main queue.
    pub fn album_handoff(&self, request: &[u8]) -> Option<String> {
        let mut state = lock(&self.shared.state);
        let private = state.history.is_private();
        let resume = state.history.resumes_public_media();
        let relaunch = &mut state.relaunch;
        relaunch
            .album
            .exchange(relaunch.profile.as_deref()?, private, resume, request)
    }

    /// Provide fresh, profile-bound authorization for persisted Jellyfin queue
    /// entries on relaunch. Install it once the client is signed in or known
    /// to be signed out. It may arrive after `RestoreQueue`: a queue waiting
    /// for it then restores, as long as nothing else was opened meanwhile,
    /// and unavailable rows of a queue that did restore become playable.
    pub fn set_jellyfin_authorizer(&self, authorizer: Option<JellyfinAuthorizer>) {
        let mut state = lock(&self.shared.state);
        state.relaunch.authorizer = authorizer;
        if state.relaunch.waiting.is_none() || state.relaunch.shown {
            state.authorize_rows();
        } else if state.relaunch.authorizer.is_some()
            && state.relaunch.pending.is_none()
            && state.can_restore()
        {
            state.authorize_waiting(false);
        }
    }

    /// Replace `QUIT_SAVE_TIMEOUT` for a test that quits and expects its queue
    /// back: a disk busy with other work can take longer than the real bound to
    /// sync the document. Returns the bound it replaced. Absent from application
    /// builds.
    #[cfg(any(test, feature = "loopback-fixtures"))]
    #[doc(hidden)]
    pub fn set_quit_save_timeout(&self, timeout: Duration) -> Duration {
        let relaunch = &mut lock(&self.shared.state).relaunch;
        relaunch.quit_answer_timeout = timeout / 2;
        std::mem::replace(&mut relaunch.quit_save_timeout, timeout)
    }

    /// Returns the limit it replaces.
    #[cfg(test)]
    pub(super) fn set_quit_answer_timeout(&self, timeout: Duration) -> Duration {
        let relaunch = &mut lock(&self.shared.state).relaunch;
        std::mem::replace(&mut relaunch.quit_answer_timeout, timeout)
    }

    pub(super) fn finish_album_write(&self) {
        let (pending, timeout) = {
            let mut state = lock(&self.shared.state);
            let relaunch = &mut state.relaunch;
            (relaunch.album.take_write(), relaunch.quit_save_timeout)
        };
        if let Some(write) = pending {
            write.finish(timeout);
        }
    }

    pub(super) fn close_for_quit(&self, queue_incomplete: bool) -> DispatchResult {
        self.finish_album_write();
        let answer = lock(&self.shared.state).relaunch.quit_answer_timeout;
        let result = self.close_preparing(queue_incomplete, move |profile, queue, slot| {
            queue_resume::prepare_within(profile, slot, queue, answer)
        });
        // Last, when everything else is on the disk. What a private session has opened may still
        // play after it, and is not what the next launch brings back.
        let state = lock(&self.shared.state);
        if !matches!(result, DispatchResult::Rejected { .. })
            && !state.history.is_private()
            && !state.playlist.is_guest()
            && let Some(profile) = &state.relaunch.profile
        {
            let _ = play_on::leave_mark(profile); // without it the next launch stays paused
        }
        drop(state);
        result
    }

    pub(super) fn close_preparing(
        &self,
        queue_incomplete: bool,
        prepare: impl FnOnce(&Path, &ResumeQueue, Slot) -> std::io::Result<queue_resume::PreparedSave>
        + Send
        + 'static,
    ) -> DispatchResult {
        let engine = &*self.shared.engine;
        let ((capture, joined), waits, generation, timeout, result) = {
            let mut state = lock(&self.shared.state);
            let forgotten = state.relaunch.forgotten;
            let waiting = state.relaunch.waiting.clone().filter(|_| !forgotten);
            // Not over a queue on the disk that this launch has not shown.
            // One that waits for its account is saved again below.
            let relaunch = &state.relaunch;
            let unshown =
                relaunch.unshown.is_some() || relaunch.waited.is_some() || relaunch.page_unshown;
            // What waits in this launch is kept beside it.
            let apart = unshown || waiting.is_some();
            let page = state
                .capture_page()
                .and_then(|it| state.without_removed(it));
            let films = state
                .capture_films()
                .and_then(|it| state.without_removed(it))
                .filter(|_| !queue_incomplete);
            let kept = !apart || state.keep_added(page.clone().or_else(|| films.clone()));
            let reopen = state.relaunch.reopen_paused;
            state.relaunch.cancel();
            state.refresh(engine, Instant::now());
            // A queue that still waits for Jellyfin authorization is saved
            // for the next launch, even if its document is not back yet.
            let capture = (!queue_incomplete)
                .then(|| {
                    state
                        .capture_queue(engine)
                        .or_else(|| state.capture_restoring())
                })
                .flatten()
                .and_then(|it| state.without_removed(it))
                .or_else(|| Some((state.relaunch.profile.clone()?, waiting?)));
            // Nothing that has not played goes over a queue that nobody has seen.
            let free = capture.is_none() && !apart;
            let page = page.filter(|_| free);
            let unopened = (free && page.is_none() && !queue_incomplete)
                .then(|| state.capture_unopened_page())
                .flatten()
                .and_then(|it| state.without_removed(it));
            let films = films.filter(|_| free && page.is_none() && unopened.is_none());
            // What waits for Play must not start by itself in the next launch.
            let waits = (page.is_some() && !reopen) || films.is_some();
            let capture = capture.or(page).or(unopened).or(films);
            // A replacement owns the final rename. Leave any pending document
            // in place until commit, even if the worker fails or times out.
            let result = state.dispatch_player_with_resume(engine, &Command::Close {}, true);
            let resumes = state.history.can_resume();
            if capture.is_none() && !(unshown && resumes) && !state.history.is_private() {
                let slots: &[Slot] = if resumes { &[Slot::Shared] } else { &SLOTS };
                state.relaunch.clear(slots);
                state.relaunch.forget_added();
            }
            let result = if kept {
                result
            } else {
                rejected(RejectReason::Unavailable)
            };
            // The rest is in the queue that is written now.
            let joined = !apart && state.relaunch.added_before.is_none();
            (
                (capture, joined),
                waits,
                state.relaunch.generation,
                state.relaunch.quit_save_timeout,
                result,
            )
        };
        self.shared.signal.notify();
        let Some((profile, queue)) = capture else {
            return result;
        };
        let save = QueueSave {
            profile,
            queue,
            waits,
            joined,
            generation,
            timeout,
        };
        if self.publish_queue(save, false, prepare).is_err() {
            return rejected(RejectReason::Unavailable);
        }
        result
    }

    /// Finish the bounded save before acknowledging the switch. A disk failure must
    /// never undo privacy or drop the in-memory copy.
    pub(super) fn save_private_checkpoint(&self, save: QueueSave) {
        let answer = save.timeout / 2;
        let saved = self.publish_queue(save, true, move |profile, queue, slot| {
            queue_resume::prepare_within(profile, slot, queue, answer)
        });
        if saved.is_err() {
            lock(&self.shared.state).queue.push(Event::Notice {
                text: "Could not save the queue for recovery after a restart.".into(),
            });
        }
    }

    fn publish_queue(
        &self,
        save: QueueSave,
        checkpoint: bool,
        prepare: impl FnOnce(&Path, &ResumeQueue, Slot) -> std::io::Result<queue_resume::PreparedSave>
        + Send
        + 'static,
    ) -> std::io::Result<()> {
        let QueueSave {
            profile,
            queue,
            waits,
            joined,
            generation,
            timeout,
        } = save;
        // Never join an unresponsive media read, or hold the state lock while
        // waiting for the worker. A cancelled or late save cannot be published.
        let written = if waits { Slot::YouTube } else { slot(&queue) };
        let folder = profile.clone();
        let kept = queue.clone();
        let (send, receive) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("queue-save".into())
            .spawn(move || {
                let _ = send.send(prepare(&profile, &queue, written));
            });
        let prepared = receive
            .recv_timeout(timeout)
            .map_err(std::io::Error::other)??;
        let mut state = lock(&self.shared.state);
        if state.relaunch.generation != generation || checkpoint && !state.history.is_private() {
            return Ok(());
        }
        prepared.commit()?;
        if checkpoint {
            state.relaunch.checkpoint = queue_resume::at_its_place(&folder, written);
        }
        let _ = queue_resume::clear_others(&folder, written);
        if joined {
            let _ = queue_resume::forget_added(&folder);
        }
        let _ = kept.save_play_next(&folder);
        let films = kept.jellyfin_refs();
        let profiles = films.iter().map(|film| &*film.profile);
        let _ = if joined {
            okp_core::jellyfin::save_viewers(&folder, profiles)
        } else {
            okp_core::jellyfin::add_viewers(&folder, profiles)
        };
        Ok(())
    }
}

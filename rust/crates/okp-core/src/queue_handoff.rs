//! The queue handoff between two starts for a shell that drives its own engine
//! (the GTK shell, #993, and the Windows shell through `okp-ffi`, #1476): what a
//! normal quit leaves of Up Next, and what the next start without a file brings back.
//!
//! A shell over `okp_session::Session` gets this from the session. Here the shell says
//! how it was started ([`ShellQueueResume::launch`]), when its player can take
//! media ([`ShellQueueResume::player_ready`]) and that something else was opened
//! ([`ShellQueueResume::cancel`]); it loads what [`ShellQueueResume::take`] returns
//! paused, and reports its front queue when it closes
//! ([`ShellQueueResume::quit`]). The document and its rules are
//! [`crate::queue_resume`]'s. Reads and writes of the queue run on threads of
//! their own: the media may be on a sleeping or disconnected volume.
//!
//! A queue that stops in a Jellyfin title cannot load at once. The shell shows it
//! with rows that open nothing and says so with [`ShellQueueResume::wait`]. When an
//! account is there, it asks its client for [`ShellQueueResume::jellyfin_rows`] and
//! gives the answer to [`ShellQueueResume::answered`], which says which rows open now
//! and whether the title may load. Until then the queue stays on disk.
//!
//! **The place of a video**, for Retry, a return and the next start, is kept once. In front
//! it is [`Place`]; a song that parks the video takes it along in
//! [`crate::media_lanes::ParkedLane`], and the return brings it back.
//! - An open sets it: what was named, else what History has, else the start.
//! - From the moment the video has come there, only its playing moves it.
//! - It is private when it was set or moved in a private session, until the video plays on
//!   outside of one. Opened again at the same place, it keeps its mark, whichever it was.
//!   A public Play or Retry takes History's place instead of a private one.
//! - History forgets the video or everything: a video that had not come to its place starts
//!   at its beginning, one that had stays where it is on screen.
//!
//! **A private session** puts what waits away whole: the shell keeps the queue, its title and
//! its place as they were, also under a song, and [`ShellQueueResume::hold`] keeps the
//! document. Nothing that happens in the session changes either. When it is over and nothing
//! of it is open or being read, the shell shows the queue as it was
//! ([`ShellQueueResume::give_back`]), and what the session added is gone. The title goes on from
//! where it was watched outside of the session since, a song that is opened next plays over the
//! queue, and an open of its title brings it back. A quit always saves it. The document goes
//! only when the title plays, something else opens ([`ShellQueueResume::let_go`]) or it is
//! closed, all outside of a private session, or when History forgets it
//! ([`ShellQueueResume::discard_held`]).
//!
//! **An active local video or Jellyfin queue** keeps playing across both switches.
//! [`ShellQueueResume::hold_local`] keeps a public snapshot and, when enabled, a checkpoint for
//! the next launch. A local video gets its public list back in place unless it was displaced.
//! A displaced queue reopens paused, with fresh grants for Jellyfin.
//!
//! **A saved queue that nobody has seen yet** is a document in [`ShellQueueResume::unshown`], and
//! nothing else says so. [`Unshown`] has the rule.
//!
//! Whether History may record the video is History's own mark and says nothing about the place.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::jellyfin;
use crate::media_lanes::MediaLane;
use crate::playlist::{Playlist, PlaylistItem};
use crate::queue_resume::{self, Fingerprint, JellyfinRef, ResumeQueue, Slot, TRIED, Unshown};
use crate::url_start::url_identity;

/// The queue in front when the shell closes.
pub struct FrontQueue<'a> {
    /// `None` when the next start must not bring this queue back: it was played in
    /// a private session, something in it was forgotten, or another open replaces it.
    pub playlist: Option<&'a Playlist>,
    pub lane: MediaLane,
    /// What the engine is opening or playing; `None` when idle or failed.
    pub source: Option<&'a PlaylistItem>,
    /// Seconds into `source`, once it has loaded.
    pub position: Option<f64>,
    pub private_session: bool,
    pub resume_enabled: bool,
}

/// The row a restored queue stops in, and where it starts.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    row: PlaylistItem,
    position: f64,
    /// It was set or reached in a private session.
    private: bool,
}

/// The rows of a queue that one account may open again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JellyfinRows(Vec<(PlaylistItem, JellyfinRef)>);

impl JellyfinRows {
    /// Whether there is nothing to ask for.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The `prepareplaylist` request of [`jellyfin::Jellyfin::request`] for them. Its
    /// batch has to be activated before the streams are used.
    #[must_use]
    pub fn request(&self) -> Value {
        let sources: Vec<_> = self
            .0
            .iter()
            .map(|(_, reference)| reference.to_playlist_source())
            .collect();
        json!({"action": "prepareplaylist", "sources": sources})
    }

    /// Only `row`, when there are others that the server may have refused for.
    #[must_use]
    pub fn only(&self, row: &PlaylistItem) -> Option<Self> {
        let one = self.0.iter().find(|(asked, _)| asked == row)?;
        (self.0.len() > 1).then(|| Self(vec![one.clone()]))
    }

    /// Whether one of them is still in `list`. Otherwise the answer is not wanted.
    #[must_use]
    pub fn still_in(&self, list: &Playlist) -> bool {
        self.0.iter().any(|(row, _)| list.items().contains(row))
    }
}

/// What the answer of a Jellyfin client changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Answered {
    /// Rows of the queue and what takes their place, also when the server does not
    /// offer the title now.
    pub rows: Vec<(PlaylistItem, PlaylistItem)>,
    /// Load the current row now, paused, this many seconds in.
    pub start: Option<f64>,
}

/// One shell process' side of the handoff.
#[derive(Debug, Default)]
pub struct ShellQueueResume {
    profile: Option<PathBuf>,
    /// The saved queue while it is read. The reader says nothing when its disk has failed, and
    /// `None` when nobody can use the document.
    pending: Option<Receiver<Option<ResumeQueue>>>,
    /// The documents that this launch has not shown. Those of a title that waits are counted by
    /// `kept`, `aside` and `held`.
    unshown: Vec<Unshown>,
    /// Documents that must not come back and that could not be removed yet, as another program had
    /// them open. Tried again when something else opens or is forgotten, and at the quit.
    doomed: Vec<Unshown>,
    /// Files in the Trash whose rows could not be taken out of a document yet, for the same reason.
    /// Tried again with the next one, and at the quit.
    rows_left: Vec<PathBuf>,
    /// Files that went to the Trash since the queue is read, which may hold them.
    gone: Vec<PathBuf>,
    ready: bool,
    private_session: bool,
    /// For a quit before the restored item has loaded: a Jellyfin title that waits for
    /// its account, or an item that is loading.
    place: Option<Place>,
    /// The document of the last start is on disk: its title waits for its account or for Play.
    kept: bool,
    /// Nobody has seen its queue: it is still read, or was not shown.
    kept_unseen: bool,
    /// It is, and the queue in it is parked: what opens now does not replace it.
    aside: bool,
    /// It is, and a private session has put its queue away: only [`Self::let_go`] and
    /// [`Self::discard_held`] drop it.
    held: bool,
    // Independent of the guest playlist, even when both point at the same file.
    public_jellyfin: Option<ResumeQueue>,
    public_local: Option<PublicLocalQueue>,
    local_resume_place: Option<(PlaylistItem, f64, Option<f64>)>,
    displaced: bool,
    checkpoint: Option<Checkpoint>,
    /// The YouTube page that came back and has not played yet.
    page: Option<PlaylistItem>,
    /// The shell opens it now, which cancels nothing: it may fail.
    page_opens: bool,
    /// The title that did not open before its queue was parked.
    parked: Option<PlaylistItem>,
    /// What the client opened of a restored queue. The addresses die with the sign-in and
    /// with the content policy; the references do not.
    opened: HashMap<String, JellyfinRef>,
    /// Films the viewer opened from the library. They play on when a new policy withdraws
    /// what they were opened with.
    films: HashMap<String, JellyfinRef>,
    /// What [`Self::quit`] keeps, until the process ends.
    saved: Option<Saved>,
    /// [`Self::quit`] has decided what the next start finds. From then on only
    /// [`Self::forget_saved`] changes it, whatever is still open or played meanwhile.
    has_quit: bool,
}

/// The exact public Up Next list, including rows not eligible for disk persistence.
#[derive(Debug)]
pub struct PublicLocalQueue {
    pub playlist: Playlist,
    pub position: f64,
    pub reopen: bool,
}

type CheckpointPublication = (Mutex<Publication>, Condvar);

#[derive(Debug)]
struct Checkpoint {
    state: Arc<CheckpointPublication>,
    edits: Arc<Mutex<()>>,
    writer: Option<JoinHandle<()>>,
}

#[derive(Debug)]
enum Publication {
    Preparing {
        quit_deadline: Option<Instant>,
        remember_viewers: bool,
    },
    Published(Unshown),
    Cancelled,
}

impl Checkpoint {
    // Serialize cancellation with publication. A slow prepare or flush
    // never holds this lock and cannot put the document back after cancellation.
    fn cancel(self) -> Publication {
        let mut state = self.state.0.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = std::mem::replace(&mut *state, Publication::Cancelled);
        self.state.1.notify_all();
        previous
    }
}

/// The queue that is written, or was, for the next start.
#[derive(Debug)]
struct Saved {
    /// Nothing when it is not known: the one of the last start, which nobody has seen, or the one
    /// that waits, until [`ShellQueueResume::kept_rows`].
    list: Option<Playlist>,
    queue: Option<ResumeQueue>,
    /// It was not written: the document of the last start is it.
    stays: bool,
    /// The files that have left it since.
    gone: Vec<PathBuf>,
    /// Nothing is written later.
    deadline: Instant,
    flush_probe_wait: Option<Duration>,
    /// It must not come back. Held while the document is published.
    taken_back: Arc<Mutex<bool>>,
}

impl ShellQueueResume {
    /// The process started. `explicit` says it was started with something to
    /// open, even if that turns out to be unusable: such a start opens that and
    /// drops the saved queue, and so does a switched-off resume setting. A
    /// private session neither reads nor drops it.
    pub fn launch(
        &mut self,
        profile: Option<&Path>,
        explicit: bool,
        private_session: bool,
        resume_enabled: bool,
    ) {
        self.cancel();
        self.profile = profile.map(Path::to_owned);
        self.private_session = private_session;
        if !private_session && (explicit || !resume_enabled) {
            self.clear();
            return;
        }
        let Some(profile) = self.profile.clone() else {
            return;
        };
        if private_session {
            self.show_none(&profile);
            return;
        }
        // Claimed or opened here, so that a slow reader never takes a later quit's queue.
        // Without a saved queue these are a few failed lookups and no thread.
        type Read = Box<dyn FnOnce() -> std::io::Result<Option<ResumeQueue>> + Send>;
        let Some(slot) = queue_resume::latest(&profile) else {
            return;
        };
        self.remove(Slot::ALL.into_iter().filter(|other| *other != slot));
        let read: Read = if slot == Slot::Shared {
            match queue_resume::claim(&profile) {
                Ok(Some((document, stored))) => {
                    self.unshown = vec![document];
                    Box::new(move || stored.read())
                }
                Ok(None) => return,
                Err(_) => {
                    self.show_none(&profile);
                    return;
                }
            }
        } else {
            match queue_resume::waiting(&profile, slot) {
                Ok(Some(stored)) => Box::new(move || stored.read()),
                Ok(None) => return,
                Err(_) => {
                    self.show_none(&profile);
                    return;
                }
            }
        };
        let (send, queue) = mpsc::channel();
        let reader = thread::Builder::new()
            .name("queue-resume".into())
            .spawn(move || {
                if let Ok(answer) = read() {
                    if answer.as_ref().is_some_and(ResumeQueue::has_jellyfin) {
                        jellyfin::learn_viewers(&profile);
                    }
                    let _ = send.send(answer);
                }
            });
        self.kept = slot != Slot::Shared;
        self.kept_unseen = self.kept;
        self.pending = reader.is_ok().then_some(queue);
    }

    /// The player can take media now.
    pub fn player_ready(&mut self) {
        self.ready = true;
    }

    /// The private session was switched. In it nothing comes back and nothing on disk
    /// changes. A title that waits for its account still waits after it.
    pub fn set_private(&mut self, private_session: bool) {
        self.private_session = private_session;
        if private_session {
            self.leave_unread();
        }
    }

    /// A private session begins, before [`Self::set_private`]. The shell has put away what
    /// waits.
    pub fn hold(&mut self) {
        self.held |= std::mem::take(&mut self.kept) | std::mem::take(&mut self.aside);
    }

    /// Freeze the active public queue without stopping playback. The original
    /// local-file API also accepts Jellyfin rows with profile-bound references. The in-memory
    /// return works even with resume disabled or a disk that does not answer.
    pub fn hold_local(&mut self, front: &FrontQueue<'_>) -> bool {
        self.hold_local_with_sync(front, std::fs::File::sync_all)
    }

    fn hold_local_with_sync(
        &mut self,
        front: &FrontQueue<'_>,
        sync: impl FnOnce(&std::fs::File) -> std::io::Result<()> + Send + 'static,
    ) -> bool {
        let Some(source) = front.source else {
            return false;
        };
        if self.private_session
            || front.private_session
            || self.has_quit
            || self.has_public_local()
            || self.held
            || self.kept
            || self.aside
            || !match source {
                PlaylistItem::Local(_) => front.lane == MediaLane::Video,
                PlaylistItem::Url(url) => {
                    jellyfin::is_direct_play(url)
                        && !jellyfin::is_unavailable_playlist_stream(url)
                        && !self.is_private_place(source)
                }
            }
        {
            return false;
        }
        let Some(list) = front.playlist.filter(|list| list.current() == Some(source)) else {
            return false;
        };
        let position = self
            .local_resume_position(source)
            .or_else(|| front.position.filter(|at| at.is_finite()))
            .or_else(|| self.place_of(source))
            .unwrap_or(0.0);
        let jellyfin = matches!(source, PlaylistItem::Url(_));
        let queue = (jellyfin || front.resume_enabled)
            .then(|| {
                self.capture(&FrontQueue {
                    resume_enabled: true,
                    position: Some(position),
                    ..*front
                })
            })
            .flatten();
        if jellyfin && queue.is_none() {
            return false;
        }
        if front.resume_enabled
            && self.pending.is_none()
            && self.unshown.is_empty()
            && let Some(profile) = self.profile.as_deref()
            && let Some(queue) = &queue
        {
            match Self::checkpoint(profile, queue, true, sync) {
                Ok(checkpoint) => self.checkpoint = Some(checkpoint),
                Err(error) => eprintln!("Could not checkpoint the queue: {}", error.kind()),
            }
        }
        self.displaced = false;
        if jellyfin {
            self.public_jellyfin = queue;
        } else {
            self.public_local = Some(PublicLocalQueue {
                playlist: list.clone(),
                position,
                reopen: false,
            });
        }
        true
    }

    fn checkpoint(
        profile: &Path,
        queue: &ResumeQueue,
        remember_viewers: bool,
        sync: impl FnOnce(&std::fs::File) -> std::io::Result<()> + Send + 'static,
    ) -> std::io::Result<Checkpoint> {
        let slot = queue.slot();
        let folder = profile.to_owned();
        let copy = queue.clone();
        let state = Arc::new((
            Mutex::new(Publication::Preparing {
                quit_deadline: None,
                remember_viewers,
            }),
            Condvar::new(),
        ));
        let publication = Arc::clone(&state);
        let writer = thread::Builder::new()
            .name("queue-checkpoint".into())
            .spawn(move || {
                let result = queue_resume::prepare_and_sync(
                    &folder,
                    slot,
                    &copy,
                    Some(Duration::from_millis(750)),
                    Fingerprint::of,
                    sync,
                )
                .and_then(|prepared| {
                    let document = prepared.checkpoint_identity(slot)?;
                    let mut state = publication.0.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Publication::Preparing {
                        quit_deadline,
                        remember_viewers,
                    } = *state
                        && quit_deadline.is_none_or(|end| Instant::now() < end)
                    {
                        prepared.commit_if_absent()?;
                        *state = Publication::Published(document);
                        if remember_viewers && copy.has_jellyfin() {
                            let films = copy.jellyfin_refs();
                            if let Err(error) = jellyfin::add_viewers(
                                &folder,
                                films.iter().map(|film| film.profile.as_str()),
                            ) {
                                eprintln!(
                                    "Could not keep the Jellyfin queue viewers: {}",
                                    error.kind()
                                );
                            }
                        }
                    }
                    Ok(())
                });
                let mut state = publication.0.lock().unwrap_or_else(PoisonError::into_inner);
                if matches!(*state, Publication::Preparing { .. }) {
                    *state = Publication::Cancelled;
                }
                publication.1.notify_all();
                if let Err(error) = result {
                    eprintln!("Could not checkpoint the queue: {}", error.kind());
                }
            })?;
        Ok(Checkpoint {
            state,
            edits: Arc::default(),
            writer: Some(writer),
        })
    }

    /// A public snapshot exists, whether or not its source is still playing.
    #[must_use]
    pub fn has_public_local(&self) -> bool {
        self.public_local.is_some() || self.public_jellyfin.is_some()
    }

    /// Retire guest playback before changing history policy only if a return is due.
    #[must_use]
    pub fn returns_local(&self) -> bool {
        self.displaced && self.has_public_local()
    }

    /// Consume only this switch's checkpoint, never another player's replacement.
    pub fn take_public_local(&mut self) -> Option<PublicLocalQueue> {
        if self.private_session || self.has_quit {
            return None;
        }
        let mut queue = self.public_local.take()?;
        self.drop_checkpoint();
        queue.reopen = self.displaced;
        if !queue.reopen
            && let Some(row) = queue.playlist.current()
        {
            self.local_resume_place = Some((row.clone(), queue.position, None));
        }
        Some(queue)
    }

    /// The uninterrupted video keeps the pre-private place until public playback advances.
    pub fn local_resume_position(&self, row: &PlaylistItem) -> Option<f64> {
        self.local_resume_place
            .as_ref()
            .filter(|(source, _, _)| same_row(source, row))
            .map(|(_, position, _)| *position)
    }

    /// The playhead at the end of the private session, for a shell that polls it.
    pub fn local_playhead_at_return(&mut self, playhead: Option<f64>) {
        if let Some((_, _, at_return)) = &mut self.local_resume_place {
            *at_return = playhead;
        }
    }

    /// The shell observed public playback of the uninterrupted video.
    pub fn local_played(&mut self, row: &PlaylistItem, position: f64) {
        if !self.private_session
            && self
                .local_resume_place
                .as_ref()
                .is_some_and(|(source, _, at_return)| {
                    same_row(source, row) && Some(position) != *at_return
                })
        {
            self.local_resume_place = None;
        }
    }

    fn remove_public_local_file(&mut self, gone: &Path) -> bool {
        let Some(queue) = &mut self.public_local else {
            return false;
        };
        let matches = |row: &PlaylistItem| matches!(row, PlaylistItem::Local(path) if queue_resume::same_name(path, gone));
        let index = queue.playlist.current_index();
        if queue.playlist.remove_unavailable_matching(matches) == 0 {
            return false;
        }
        if queue.playlist.is_empty() {
            self.public_local = None;
        } else if queue.playlist.current().is_none() {
            queue
                .playlist
                .set_current_index(index.unwrap_or_default().min(queue.playlist.len() - 1));
            queue.position = 0.0;
            self.displaced = true;
        }
        true
    }

    fn remove_public_jellyfin_file(&mut self, gone: &Path) -> bool {
        let changed = self.public_jellyfin.as_ref().is_some_and(|queue| {
            queue.entries.iter().any(|entry| {
                entry
                    .local_path()
                    .is_some_and(|path| queue_resume::same_name(path, gone))
            })
        });
        if changed {
            self.public_jellyfin = self
                .public_jellyfin
                .take()
                .and_then(|queue| queue.without_file(gone));
        }
        changed
    }

    /// Removing a local History entry edits only the public snapshot and its checkpoint.
    pub fn forget_public_local_file(&mut self, gone: &Path) {
        if self.remove_public_local_file(gone) | self.remove_public_jellyfin_file(gone) {
            self.edit_checkpoint(&[gone.to_owned()], 0);
        }
    }

    fn drop_checkpoint(&mut self) {
        if let Some(Publication::Published(document)) =
            self.checkpoint.take().map(Checkpoint::cancel)
            && Self::refuses(&document, 0)
        {
            self.doomed.push(document);
        }
    }

    /// Return a displaced queue that played Jellyfin, with fresh grants needed for any Jellyfin rows.
    pub fn take_public_jellyfin(&mut self) -> Option<ResumeQueue> {
        if self.private_session || self.has_quit {
            return None;
        }
        let queue = self.public_jellyfin.take()?;
        self.drop_checkpoint();
        self.displaced.then_some(queue)
    }

    /// Signing out invalidates Jellyfin grants and removes their rows from a held local queue.
    pub fn forget_jellyfin_checkpoint(&mut self, explicit_sign_out: bool) {
        if explicit_sign_out {
            // A pending checkpoint can still finish, but must respect Sign Out.
            if let Some(checkpoint) = &self.checkpoint
                && let Publication::Preparing {
                    remember_viewers, ..
                } = &mut *lock(&checkpoint.state.0)
            {
                *remember_viewers = false;
            }
            if let Some(profile) = &self.profile
                && let Err(error) = jellyfin::forget_viewers(profile)
            {
                eprintln!("Could not remove saved queue viewers: {}", error.kind());
            }
        }
        let is_jellyfin = |row: &PlaylistItem| matches!(row, PlaylistItem::Url(url) if jellyfin::is_direct_play(url));
        let jellyfin = self
            .public_jellyfin
            .take_if(|queue| queue.current_is_jellyfin());
        let withdrew_current = jellyfin.is_some();
        if let Some(queue) = jellyfin {
            let lane = queue.lane();
            let streams = queue.unavailable_jellyfin_rows();
            let mut list = Playlist::default();
            if queue.restore_rows(&mut list, streams) {
                list.withdraw_matching(is_jellyfin, |_| true);
                self.public_jellyfin =
                    ResumeQueue::capture_for_play(&list, 0.0).map(|queue| queue.in_lane(lane));
                self.displaced |= self.public_jellyfin.is_some();
            }
        }
        let mixed = self
            .public_local
            .as_mut()
            .is_some_and(|queue| queue.playlist.remove_unavailable_matching(is_jellyfin) > 0);
        if (withdrew_current || mixed) && self.checkpoint.is_some() {
            // Cancel any in-flight write and remove the old document before publishing
            // the remaining public rows.
            self.drop_checkpoint();
            self.write_public_checkpoint(!explicit_sign_out);
        }
    }

    /// Whether a document is held that [`Self::give_back`] has not taken back.
    #[must_use]
    pub fn is_holding(&self) -> bool {
        self.held
    }

    /// The private session is over, and the shell shows the queue as it was: `row` waits
    /// `position` seconds in, `parked` under a song or in front.
    pub fn give_back(&mut self, row: PlaylistItem, position: f64, parked: bool) {
        if parked {
            self.page = Some(&row).filter(|row| is_youtube(row)).cloned();
            self.parked = Some(row);
            self.aside |= std::mem::take(&mut self.held);
            return;
        }
        self.kept |= std::mem::take(&mut self.held);
        self.wait(row, position);
        if let Some(place) = &mut self.place {
            place.private = false;
        }
    }

    /// Something else was opened outside of a private session: what was put away for one
    /// does not come back.
    pub fn let_go(&mut self) {
        self.discard_held();
    }

    /// History forgot the queue that was put away.
    pub fn discard_held(&mut self) {
        self.public_jellyfin = None;
        self.public_local = None;
        self.local_resume_place = None;
        self.drop_checkpoint();
        self.discard_held_waiting();
    }

    /// Discard only the queue that waited, independent of the active local snapshot.
    pub fn discard_held_waiting(&mut self) {
        if std::mem::take(&mut self.held) && !self.has_quit {
            self.remove(WAITING);
        }
    }

    /// Something else was opened, closed or asked for: nothing comes back. For a shell that does not
    /// tell [`Self::leaves`] from [`Self::replaces`].
    pub fn cancel(&mut self) {
        self.replaces();
        self.leaves();
    }

    /// A new queue is in front, which the viewer opened outside of a private session. It replaces the
    /// one that nobody has seen. Not for what a private session has chosen, also when that opens or
    /// moves on after it.
    pub fn replaces(&mut self) {
        if self.private_session {
            self.displaced |= self.has_public_local();
            return;
        }
        self.discard_unshown();
        if self.kept_unseen {
            self.drop_kept();
        }
    }

    /// What was in front goes, as it was closed or something else opens. A queue that nobody has seen
    /// stays on disk: only what [`Self::replaces`] it costs it, and that may have been in front only
    /// for a private session.
    pub fn leaves(&mut self) {
        self.local_resume_place = None;
        self.displaced |= self.private_session && self.has_public_local();
        self.leave_unread();
        if self.page_opens {
            return;
        }
        self.place = None;
        // A parked page has not played, also when a cleared history took its document.
        let parked = self.page.as_ref().is_some_and(|page| self.is_parked(page));
        if !self.aside && !parked {
            self.page = None;
        }
        if !self.private_session && !self.kept_unseen {
            self.drop_kept();
        }
    }

    /// Something was chosen that may open nothing in the end. A queue that is still being
    /// read does not come over it now. It stays on disk until something opens, as one that waits
    /// for its account does.
    pub fn leave_unread(&mut self) {
        self.pending = None;
        self.gone.clear();
    }

    /// What nobody has seen does not come back.
    fn discard_unshown(&mut self) {
        self.leave_unread();
        let mut unshown = std::mem::take(&mut self.unshown);
        if !self.has_quit {
            self.remove_doomed();
            unshown.retain(|document| Self::refuses(document, 0));
            self.doomed.append(&mut unshown);
        }
    }

    /// Try once more, without a wait: this runs where the shell draws its window.
    fn remove_doomed(&mut self) {
        self.doomed
            .retain(|document| Self::refuses(document, TRIED));
    }

    fn refuses(document: &Unshown, tries: u32) -> bool {
        let removed = document.take_away_with(tries).map(drop);
        let refused = removed.is_err();
        drop_all(removed);
        refused
    }

    /// The documents of a launch that shows none of them. One that must not come back is not of them.
    fn show_none(&mut self, profile: &Path) {
        let mut unshown = queue_resume::all_unshown(profile);
        unshown.retain(|document| !self.doomed.contains(document));
        self.unshown = unshown;
    }

    /// The local file `gone` went to the Trash. Unlike what leaves History it costs a queue that is
    /// on disk only its own rows. The shell takes them out of the queues it shows.
    pub fn file_left(&mut self, gone: &Path) {
        if self.has_quit {
            return; // `saved_without` does it
        }
        if self.pending.is_some() {
            self.gone.push(gone.to_owned());
        }
        self.forget_public_local_file(gone);
        self.remove_doomed(); // first: a document that is changed is another one
        let tries = if self.rows_left.is_empty() { 0 } else { TRIED };
        self.rows_left.push(gone.to_owned());
        self.take_rows_out(tries);
    }

    fn edit_checkpoint(&mut self, gone: &[PathBuf], tries: u32) {
        let Some(checkpoint) = self.checkpoint.take() else {
            return;
        };
        match checkpoint.cancel() {
            Publication::Preparing {
                remember_viewers, ..
            } => {
                self.write_public_checkpoint(remember_viewers);
            }
            Publication::Published(document) => {
                let left = document
                    .without_checkpoint_files(gone, tries)
                    .unwrap_or_else(|error| {
                        eprintln!("Could not change the checkpoint: {}", error.kind());
                        Some(document)
                    });
                self.checkpoint = left.map(|document| Checkpoint {
                    state: Arc::new((Mutex::new(Publication::Published(document)), Condvar::new())),
                    edits: Arc::default(),
                    writer: None,
                });
            }
            Publication::Cancelled => {}
        }
    }

    fn write_public_checkpoint(&mut self, remember_viewers: bool) {
        let queue = self.public_jellyfin.clone().or_else(|| {
            let public = self.public_local.as_ref()?;
            ResumeQueue::capture(&public.playlist, public.position)
        });
        if let (Some(profile), Some(queue)) = (&self.profile, queue) {
            self.checkpoint =
                Self::checkpoint(profile, &queue, remember_viewers, std::fs::File::sync_all)
                    .map_err(|error| eprintln!("Could not checkpoint the queue: {}", error.kind()))
                    .ok();
        }
    }

    /// Take the rows of all files in [`Self::rows_left`] out of the documents, each of which is
    /// written once.
    fn take_rows_out(&mut self, tries: u32) {
        if self.rows_left.is_empty() {
            return;
        }
        let gone = std::mem::take(&mut self.rows_left);
        let mut done = true;
        let mut refused = |error: std::io::Error| {
            eprintln!("Could not change the saved queue: {}", error.kind());
            done = false;
        };
        for document in std::mem::take(&mut self.unshown) {
            match document.without_files(&gone, tries) {
                Ok(left) => self.unshown.extend(left),
                Err(error) => {
                    refused(error);
                    self.unshown.push(document);
                }
            }
        }
        if (self.kept || self.aside || self.held)
            && let Some(profile) = &self.profile
        {
            for slot in WAITING {
                // One that must not come back is removed whole, and is known by what is in it now.
                if queue_resume::at_its_place(profile, slot)
                    .is_some_and(|document| self.doomed.contains(&document))
                {
                    continue;
                }
                if let Err(error) = queue_resume::leave_all_out(profile, slot, &gone, tries) {
                    refused(error);
                }
            }
        }
        if !done {
            self.rows_left = gone;
        }
    }

    /// History was cleared or something was removed from it. Any unseen queue may
    /// hold it, even if a later launch already stopped the read.
    pub fn discard_unread(&mut self) {
        self.discard_unshown();
        if self.kept_unseen {
            self.drop_kept();
        }
    }

    /// The queue that waits for its account must not come back either: what was
    /// removed from History is in it.
    pub fn discard_kept(&mut self) {
        self.discard_unread();
        self.kept |= std::mem::take(&mut self.aside);
        self.drop_kept();
    }

    /// The saved queue, once, when it was read and the player is ready. The
    /// caller loads its current item paused, drops the queue, or, when
    /// [`ResumeQueue::current_waits`], shows it and calls [`Self::wait`].
    pub fn take(&mut self) -> Option<ResumeQueue> {
        if !self.ready {
            return None;
        }
        let answer = match self.pending.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            answer => answer,
        };
        self.pending = None;
        let gone = std::mem::take(&mut self.gone);
        let queue = answer.ok()?; // its disk has failed, and may answer the next start
        self.kept_unseen = false;
        let unshown = std::mem::take(&mut self.unshown);
        for document in unshown {
            match document.take_away() {
                Ok(true) => {}
                Ok(false) => return None, // another launch has it
                Err(error) => {
                    eprintln!("Could not take the saved queue: {}", error.kind());
                    self.unshown.push(document);
                    return None;
                }
            }
        }
        gone.iter()
            .try_fold(queue?, |queue, gone| queue.without_file(gone))
    }

    /// Whether a saved queue may still come back: [`Self::take`] is worth asking again.
    #[must_use]
    pub fn is_reading(&self) -> bool {
        self.pending.is_some()
    }

    /// The taken queue is loading `row`, `position` seconds in.
    pub fn restoring(&mut self, row: PlaylistItem, position: f64) {
        // A title that did not open is in front again, so what opens next replaces it.
        if self.is_parked(&row)
            || matches!(&row, PlaylistItem::Url(url) if jellyfin::is_resume_placeholder(url))
            || self.waits_for_play(&row)
        {
            self.kept |= std::mem::take(&mut self.aside);
            self.parked = None;
        }
        self.set_place(row, position);
    }

    /// The shell opens `row`, `position` seconds in. Until its source says where it is, and
    /// also when it never loads, Retry and the next start go on from there.
    pub fn opens(&mut self, row: PlaylistItem, position: f64) {
        self.set_place(row, position);
    }

    fn set_place(&mut self, row: PlaylistItem, position: f64) {
        // Said again of the same place, it is no more and no less private than it was.
        let same = self.place.as_ref();
        let same = same.filter(|place| same_row(&place.row, &row) && place.position == position);
        let private = same.map_or(self.private_session, |place| place.private);
        self.place = Some(Place {
            row,
            position,
            private,
        });
    }

    /// Whether `row` came to its place in a private session and has not played on since.
    #[must_use]
    pub fn is_private_place(&self, row: &PlaylistItem) -> bool {
        let place = self.place.as_ref();
        place.is_some_and(|place| place.private && same_row(&place.row, row))
    }

    /// The shell opened `row` again at a place it had: that is as private as it was, whether
    /// or not the session is private now.
    pub fn keep_mark(&mut self, row: &PlaylistItem, private: bool) {
        if let Some(place) = &mut self.place
            && same_row(&place.row, row)
        {
            place.private = private;
        }
    }

    /// The taken queue is on screen, and `row`, its current one, opens nothing until
    /// its account is there or, a YouTube page, until Play. Then it starts `position`
    /// seconds in.
    pub fn wait(&mut self, row: PlaylistItem, position: f64) {
        self.page = Some(&row).filter(|row| is_youtube(row)).cloned();
        self.restoring(row, position);
    }

    /// Whether `row` came back from the last start and has not played since: a YouTube page
    /// that waits for Play, or that failed to open. Its failure starts nothing else.
    #[must_use]
    pub fn waits_for_play(&self, row: &PlaylistItem) -> bool {
        self.page.as_ref().is_some_and(|page| same_row(page, row))
    }

    /// The shell opens the page that waits, from `true` until it has handed it to the engine.
    /// The page may still fail, so [`Self::cancel`] meanwhile drops neither it nor its document.
    pub fn page_opens(&mut self, opens: bool) {
        self.page_opens = opens && self.page.is_some();
    }

    /// The page plays now. Up Next goes on from here like any other queue, and what is on
    /// disk is an old copy.
    pub fn page_plays(&mut self) {
        if self.page.take().is_some() && !self.private_session {
            self.drop_kept();
        }
    }

    /// The shell parks the queue that waits, to play something over it. It stays on disk
    /// until the shell shows it again with [`Self::wait`] or closes.
    pub fn set_aside(&mut self) {
        self.parked = self.place.take().map(|place| place.row);
        self.aside |= std::mem::take(&mut self.kept);
    }

    /// Whether `row` was parked with [`Self::set_aside`]: it has not had its turn yet.
    #[must_use]
    pub fn is_parked(&self, row: &PlaylistItem) -> bool {
        self.parked
            .as_ref()
            .is_some_and(|parked| same_row(parked, row))
    }

    /// The engine plays `row` and is `position` seconds in. When its source breaks off
    /// later, Retry and the next start go on from there.
    pub fn plays(&mut self, row: &PlaylistItem, position: f64) {
        if let Some(place) = &mut self.place
            && same_row(&place.row, row)
            && place.position != position
        {
            place.position = position;
            place.private = self.private_session;
        }
    }

    /// The viewer opened the film `url` from the library: a quit can name it also when a
    /// new content policy has withdrawn its address meanwhile.
    pub fn opened_film(&mut self, url: &str) {
        if let Some((profile, item, edition)) = jellyfin::resume_pin(url) {
            let film = JellyfinRef {
                profile,
                item,
                edition,
            };
            self.films.insert(url.to_owned(), film);
        }
    }

    /// The rows of `list` whose address is gone, with the account or the content policy it
    /// was given under, and rows that wait for the account again to take their place.
    /// `all`: the account is being left, so the others go too.
    #[must_use]
    pub fn wait_again(&self, list: &Playlist, all: bool) -> Vec<(PlaylistItem, PlaylistItem)> {
        let again = |row: &PlaylistItem| {
            let PlaylistItem::Url(url) = row else {
                return None;
            };
            let reference = self.opened.get(url)?;
            (all || jellyfin::resume_pin(url).is_none())
                .then(|| (row.clone(), PlaylistItem::Url(reference.unavailable_row())))
        };
        list.items().iter().filter_map(again).collect()
    }

    /// Where `row` starts, when it is the title that waits for its account or that came
    /// back and was not replaced since.
    #[must_use]
    pub fn place_of(&self, row: &PlaylistItem) -> Option<f64> {
        let place = self.place.as_ref();
        let place = place.filter(|place| same_row(&place.row, row))?;
        Some(place.position)
    }

    /// What to ask the client for, whose `visibility` reply named `profile` as its
    /// `playlistProfile`. The rows of another account or server are left out: they stay
    /// as they are and wait for their own.
    #[must_use]
    pub fn jellyfin_rows(&self, list: &Playlist, profile: Option<&str>) -> JellyfinRows {
        self.jellyfin_rows_since(list, profile, &[])
    }

    /// [`Self::jellyfin_rows`], also for rows of `earlier` profiles that the same sign-in
    /// had, or that belong to the same authenticated viewer. The client checks each title again
    /// under the current policy.
    #[must_use]
    pub fn jellyfin_rows_since(
        &self,
        list: &Playlist,
        profile: Option<&str>,
        earlier: &[String],
    ) -> JellyfinRows {
        let Some(profile) = profile.filter(|_| !self.private_session) else {
            return JellyfinRows::default();
        };
        let mut rows = queue_resume::unauthorized_rows(list);
        rows.retain(|(_, row)| {
            row.profile == profile
                || earlier.contains(&row.profile)
                || jellyfin::same_viewer(profile, &row.profile)
        });
        for (_, row) in &mut rows {
            profile.clone_into(&mut row.profile);
        }
        JellyfinRows(rows)
    }

    /// The client answered `asked` with `streams`, one for each. `None` when that is no
    /// answer to it. The current row starts only while nothing else was opened since.
    pub fn answered(
        &mut self,
        asked: &JellyfinRows,
        streams: Vec<String>,
        list: &Playlist,
    ) -> Option<Answered> {
        if streams.len() != asked.0.len()
            || !streams.iter().all(|url| jellyfin::is_direct_play(url))
        {
            return None;
        }
        let mut start = None;
        let mut rows = Vec::with_capacity(streams.len());
        for ((row, reference), stream) in asked.0.iter().zip(streams) {
            self.opened.insert(stream.clone(), reference.clone());
            let opens = !jellyfin::is_unavailable_playlist_stream(&stream);
            let stream = PlaylistItem::Url(stream);
            if let Some(place) = &mut self.place
                && place.row == *row
            {
                place.row = stream.clone();
                if opens && !self.private_session && list.current() == Some(row) {
                    start = Some(place.position);
                }
            }
            rows.push((row.clone(), stream));
        }
        Some(Answered { rows, start })
    }

    fn drop_kept(&mut self) {
        self.kept_unseen = false;
        if std::mem::take(&mut self.kept) && !self.has_quit {
            self.remove(WAITING);
        }
    }

    fn clear(&mut self) {
        self.kept = false;
        self.aside = false;
        self.held = false;
        self.unshown.clear();
        self.remove(Slot::ALL);
    }

    /// Remove these documents, now or as soon as that is possible.
    fn remove(&mut self, slots: impl IntoIterator<Item = Slot>) {
        let Some(profile) = &self.profile else {
            return;
        };
        for slot in slots {
            // One that was refused before is not waited for again.
            let refused = self.doomed.iter().any(|document| document.is_in(slot));
            let removed = queue_resume::clear_with(profile, slot, if refused { TRIED } else { 0 });
            if removed.is_err()
                && let Some(document) = queue_resume::at_its_place(profile, slot)
                && !self.doomed.contains(&document)
            {
                self.doomed.push(document);
            }
            drop_all(removed);
        }
    }

    /// The shell closes: keep `front` for the next start, or make sure nothing
    /// comes back. Returns the thread that writes, which publishes nothing once
    /// `grace` has passed.
    pub fn quit(&mut self, front: &FrontQueue<'_>, grace: Duration) -> Option<JoinHandle<()>> {
        self.quit_with_play_on(front, grace, false)
    }

    /// Publish the permission mark only after the playing queue is saved.
    pub fn quit_with_play_on(
        &mut self,
        front: &FrontQueue<'_>,
        grace: Duration,
        was_playing: bool,
    ) -> Option<JoinHandle<()>> {
        self.quit_with(front, Instant::now() + grace, None, was_playing)
    }

    /// Keep the queue on an ordinary close even if the profile disk is slow. The shell
    /// owns the worker and can still exit to hand off an explicit open. Give the media
    /// probe its own short wait and keep the remaining time for the staged write.
    pub fn quit_after_flush(
        &mut self,
        front: &FrontQueue<'_>,
        deadline: Instant,
        probe_wait: Duration,
        was_playing: bool,
    ) -> Option<JoinHandle<()>> {
        self.quit_with(front, deadline, Some(probe_wait), was_playing)
    }

    fn quit_with(
        &mut self,
        front: &FrontQueue<'_>,
        deadline: Instant,
        flush_probe_wait: Option<Duration>,
        was_playing: bool,
    ) -> Option<JoinHandle<()>> {
        let writer = self.keep(front, deadline, flush_probe_wait, was_playing);
        self.has_quit = true;
        writer
    }

    fn keep(
        &mut self,
        front: &FrontQueue<'_>,
        deadline: Instant,
        flush_probe_wait: Option<Duration>,
        was_playing: bool,
    ) -> Option<JoinHandle<()>> {
        self.remove_doomed();
        self.take_rows_out(TRIED);
        let unread = self.pending.take().is_some() || !self.unshown.is_empty();
        let profile = self.profile.clone()?;
        let stays = |list: Option<&Playlist>| {
            Some(Saved {
                list: list.cloned(),
                queue: None,
                stays: true,
                gone: Vec::new(),
                deadline,
                flush_probe_wait,
                taken_back: Arc::default(),
            })
        };
        if self.has_public_local() && !front.resume_enabled {
            self.discard_held();
        }
        if front.private_session {
            self.saved = unread.then(|| stays(None)).flatten();
            let checkpoint = self.checkpoint.as_mut()?;
            let mut state = checkpoint
                .state
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Publication::Preparing { quit_deadline, .. } = &mut *state {
                *quit_deadline = Some(deadline);
            }
            return checkpoint.writer.take();
        }
        let queue = self.capture(front);
        if queue.is_none() {
            // What waits for its account is on disk already, unless something was opened
            // or forgotten since, and so is what nobody has seen.
            let on_disk = self.kept || self.aside || unread;
            // A failed private open may leave a place without a row. It cannot be
            // a move away from a waiting row that was never shown.
            let left = !self.held
                && (!on_disk || (!unread && !self.kept_unseen && self.waiting_row_left(front)));
            if left || !front.resume_enabled {
                self.clear();
            } else if unread {
                self.saved = stays(None);
            } else if self.kept {
                // The one in front, which waits, is on disk as it is.
                self.saved = stays(front.playlist);
            }
            return None;
        }
        let taken_back = Arc::<Mutex<bool>>::default();
        self.saved = Some(Saved {
            list: front.playlist.cloned(),
            queue: queue.clone(),
            stays: false,
            gone: Vec::new(),
            deadline,
            flush_probe_wait,
            taken_back: Arc::clone(&taken_back),
        });
        thread::Builder::new()
            .name("queue-quit".into())
            .spawn(move || {
                if let Some(queue) = queue {
                    match save_on_close(&profile, &queue, deadline, flush_probe_wait, &taken_back) {
                        Ok(()) if was_playing && !*lock(&taken_back) => {
                            let _ = crate::play_on::leave_mark(&profile);
                        }
                        Ok(()) => {}
                        Err(error) => eprintln!("Could not keep the queue: {}", error.kind()),
                    }
                }
            })
            .ok()
    }

    /// The queue that waits stayed on disk at [`Self::quit`], while an open that would replace it
    /// was being read. These are its rows.
    pub fn kept_rows(&mut self, list: &Playlist) {
        let place = self.place.as_ref().map(|place| &place.row);
        if let Some(saved) = &mut self.saved
            && saved.list.is_none()
            && list
                .current()
                .zip(place)
                .is_some_and(|(row, place)| same_row(row, place))
        {
            saved.list = Some(list.clone());
        }
    }

    /// The local file `gone` left after [`Self::quit`]: its rows do not come back, the others do.
    /// Returns what writes the queue anew, which takes as long as the disk does.
    pub fn saved_without(&mut self, gone: &Path) -> Option<Box<dyn FnOnce() + Send>> {
        if self.has_quit && self.private_session && self.has_public_local() {
            if !(self.remove_public_local_file(gone) | self.remove_public_jellyfin_file(gone)) {
                return None;
            }
            let checkpoint = self.checkpoint.as_ref()?;
            let publication = Arc::clone(&checkpoint.state);
            let edits = Arc::clone(&checkpoint.edits);
            let gone = gone.to_owned();
            return Some(Box::new(move || {
                // A checkpoint can still be flushing at quit. Wait and edit it on this worker.
                let _edit = lock(&edits);
                let state = publication
                    .1
                    .wait_while(lock(&publication.0), |state| {
                        matches!(state, Publication::Preparing { .. })
                    })
                    .unwrap_or_else(PoisonError::into_inner);
                let Publication::Published(document) = &*state else {
                    return;
                };
                let document = document.clone();
                drop(state);
                match document.without_checkpoint_files(&[gone], TRIED) {
                    Ok(left) => {
                        *lock(&publication.0) =
                            left.map_or(Publication::Cancelled, Publication::Published)
                    }
                    Err(error) => eprintln!("Could not change the checkpoint: {}", error.kind()),
                }
            }));
        }
        let source = PlaylistItem::Local(gone.to_owned());
        let saved = self.saved.as_mut()?;
        // What nobody has seen stayed on disk, and only its document says what is in it.
        let unseen = saved.list.is_none().then(|| gone.to_owned());
        if let Some(list) = &mut saved.list
            && list.remove_unavailable_source(&source) == 0
        {
            return None;
        }
        *lock(&saved.taken_back) = true;
        saved.taken_back = Arc::default();
        saved.gone.push(gone.to_owned());
        saved.queue = saved
            .queue
            .take()
            .and_then(|queue| queue.without_file(gone));
        let profile = self.profile.clone()?;
        let (queue, deadline) = (saved.queue.clone(), saved.deadline);
        let flush_probe_wait = saved.flush_probe_wait;
        let gone = saved.gone.clone();
        let stays = saved.stays;
        let taken_back = Arc::clone(&saved.taken_back);
        Some(Box::new(move || {
            if let Some(gone) = unseen {
                let published = lock(&taken_back);
                for slot in Slot::ALL.into_iter().filter(|_| !*published) {
                    drop_all(queue_resume::leave_out(&profile, slot, &gone));
                }
                return;
            }
            let on_disk = || {
                let slot = queue_resume::latest(&profile)?;
                let queue = queue_resume::waiting(&profile, slot).ok()??.read().ok()??;
                gone.iter()
                    .try_fold(queue, |queue, gone| queue.without_file(gone))
            };
            let written = queue
                .or_else(|| stays.then(on_disk).flatten())
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
                .and_then(|queue| {
                    save_on_close(&profile, &queue, deadline, flush_probe_wait, &taken_back)
                });
            if written.is_err() {
                // Rather none than one that opens with a file that is gone.
                drop_all(queue_resume::clear(&profile));
                drop_waiting(&profile);
            }
        }))
    }

    /// `source` left History after [`Self::quit`]: as before it, a queue that holds it does not
    /// come back.
    pub fn forget_saved(&mut self, source: &PlaylistItem) {
        let holds = |saved: &mut Saved| {
            let list = saved.list.as_ref();
            list.is_none_or(|list| queue_resume::contains_source(list, source))
        };
        let Some(saved) = self.saved.take_if(holds) else {
            return;
        };
        let mut taken_back = lock(&saved.taken_back);
        *taken_back = true;
        if let Some(profile) = &self.profile {
            drop_all(queue_resume::clear(profile));
            drop_waiting(profile);
        }
    }

    /// The title that waited is not the current row any more: the viewer chose another one.
    fn waiting_row_left(&self, front: &FrontQueue<'_>) -> bool {
        self.place
            .as_ref()
            .zip(front.playlist)
            .is_some_and(|(place, list)| {
                !list.current().is_some_and(|row| same_row(row, &place.row))
            })
    }

    fn capture(&self, front: &FrontQueue<'_>) -> Option<ResumeQueue> {
        let list = front.playlist?;
        if !front.resume_enabled {
            return None;
        }
        let current = list.current()?;
        let place = self.place_of(current);
        let position = self.local_resume_position(current).or(front.position);
        let mut again = self.wait_again(list, false);
        again.extend(list.items().iter().filter_map(|row| {
            let PlaylistItem::Url(url) = row else {
                return None;
            };
            let film = self.films.get(url)?;
            jellyfin::resume_pin(url)
                .is_none()
                .then(|| (row.clone(), PlaylistItem::Url(film.unavailable_row())))
        }));
        // One that the server refused before stays unavailable while it is asked again.
        let refused = matches!(current, PlaylistItem::Url(url)
            if jellyfin::is_unavailable_playlist_stream(url));
        let gone = refused || again.iter().any(|(row, _)| row == current);
        let mut list = list.clone();
        for (row, waits) in again {
            list.replace_item(&row, waits);
        }
        let queue = match front.source {
            Some(source) if !same_row(source, current) => None,
            // A live broadcast has no place, and a page that is still opening has none yet.
            Some(source) if is_youtube(source) => {
                ResumeQueue::capture(&list, position.or(place).unwrap_or(0.0))
            }
            Some(_) if !gone => ResumeQueue::capture(&list, position.or(place)?),
            Some(_) => ResumeQueue::capture_waiting(&list, position.or(place)?),
            None => ResumeQueue::capture_waiting(&list, place?),
        };
        Some(queue?.in_lane(front.lane))
    }
}

/// Whether both are one row of Up Next. The engine opens an address without the time in it.
#[must_use]
pub fn same_row(one: &PlaylistItem, other: &PlaylistItem) -> bool {
    match (one, other) {
        (PlaylistItem::Url(one), PlaylistItem::Url(other)) => {
            one == other || url_identity(one) == url_identity(other)
        }
        _ => one == other,
    }
}

fn is_youtube(row: &PlaylistItem) -> bool {
    matches!(row, PlaylistItem::Url(url) if crate::youtube_open::is_youtube_url(url))
}

fn drop_all(result: std::io::Result<()>) {
    if let Err(error) = result {
        eprintln!("Could not drop the saved queue: {}", error.kind());
    }
}

/// The documents that stay on disk while their title waits.
const WAITING: [Slot; 2] = [Slot::Jellyfin, Slot::YouTube];

fn drop_waiting(profile: &Path) {
    for slot in WAITING {
        drop_all(queue_resume::clear_in(profile, slot));
    }
}

fn lock<T>(taken_back: &Mutex<T>) -> MutexGuard<'_, T> {
    taken_back.lock().unwrap_or_else(PoisonError::into_inner)
}

fn save_on_close(
    profile: &Path,
    queue: &ResumeQueue,
    deadline: Instant,
    flush_probe_wait: Option<Duration>,
    taken_back: &Mutex<bool>,
) -> std::io::Result<()> {
    let Some(probe_wait) = flush_probe_wait else {
        return save(profile, queue, deadline, taken_back, Fingerprint::of);
    };
    let slot = queue.slot();
    // A detached media volume still has a bounded time to identify the current file.
    // Publish only after the staged write and flush have finished within the close budget.
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(probe_wait);
    let prepared = queue_resume::prepare_within(profile, slot, queue, wait)?;
    let taken_back = lock(taken_back);
    if *taken_back {
        return Ok(());
    }
    if Instant::now() >= deadline {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    prepared.commit()?;
    queue_resume::clear_others(profile, slot)
}

/// One quit leaves one document.
fn save(
    profile: &Path,
    queue: &ResumeQueue,
    deadline: Instant,
    taken_back: &Mutex<bool>,
    ask: impl FnOnce(&Path) -> std::io::Result<Option<Fingerprint>> + Send + 'static,
) -> std::io::Result<()> {
    save_with_sync(
        profile,
        queue,
        deadline,
        taken_back,
        ask,
        std::fs::File::sync_all,
    )
}

fn save_with_sync(
    profile: &Path,
    queue: &ResumeQueue,
    deadline: Instant,
    taken_back: &Mutex<bool>,
    ask: impl FnOnce(&Path) -> std::io::Result<Option<Fingerprint>> + Send + 'static,
    sync: impl FnOnce(&std::fs::File) -> std::io::Result<()> + Send + 'static,
) -> std::io::Result<()> {
    let slot = queue.slot();
    // Half of the time: the document has to be written after that.
    let wait = deadline.saturating_duration_since(Instant::now()) / 2;
    // All bytes are written before sync. Reserve half the remaining grace for rename and
    // cleanup. A slow flush may finish afterwards, but it can never publish a stale queue.
    let prepared = queue_resume::prepare_and_sync(profile, slot, queue, Some(wait), ask, |file| {
        let file = file.try_clone()?;
        let (send, receive) = mpsc::channel();
        thread::Builder::new()
            .name("queue-sync".into())
            .spawn(move || {
                let _ = send.send(sync(&file));
            })?;
        let left = deadline.saturating_duration_since(Instant::now());
        match receive.recv_timeout(left / 2) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(std::io::Error::other("queue sync stopped"))
            }
        }
    })?;
    let taken_back = lock(taken_back);
    if *taken_back {
        return Ok(());
    }
    if Instant::now() >= deadline {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    prepared.commit()?;
    let refs = queue.jellyfin_refs();
    if let Err(error) = jellyfin::save_viewers(profile, refs.iter().map(|row| row.profile.as_str()))
    {
        eprintln!(
            "Could not keep the Jellyfin queue viewers: {}",
            error.kind()
        );
    }
    queue_resume::clear_others(profile, slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://www.youtube.com/watch?v=SameVideo01";
    const NEXT: &str = "https://www.youtube.com/watch?v=OtherVid_-2";
    const WAIT: Duration = Duration::from_secs(20);

    fn url(address: &str) -> PlaylistItem {
        PlaylistItem::Url(address.to_owned())
    }

    /// Two pages, the first one in front.
    fn pages() -> Playlist {
        Playlist::from_items(vec![url(PAGE), url(NEXT)], Some(&url(PAGE)), false)
    }

    fn front<'a>(list: &'a Playlist, source: Option<&'a PlaylistItem>) -> FrontQueue<'a> {
        FrontQueue {
            playlist: Some(list),
            lane: MediaLane::Video,
            source,
            position: None,
            private_session: false,
            resume_enabled: true,
        }
    }

    fn front_at(list: &Playlist, position: f64) -> FrontQueue<'_> {
        FrontQueue {
            position: Some(position),
            ..front(list, list.current())
        }
    }

    fn quit(side: &mut ShellQueueResume, front: &FrontQueue<'_>) {
        if let Some(writer) = side.quit(front, WAIT) {
            writer.join().unwrap();
        }
    }

    /// The next start, with the queue that is shown.
    fn start(profile: &Path) -> (ShellQueueResume, Option<(Playlist, f64)>) {
        let mut side = ShellQueueResume::default();
        side.launch(Some(profile), false, false, true);
        side.player_ready();
        let deadline = Instant::now() + WAIT;
        let queue = loop {
            if let Some(queue) = side.take() {
                break queue;
            }
            if !side.is_reading() {
                return (side, None);
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        };
        assert!(queue.current_is_youtube());
        let position = queue.position;
        let mut list = Playlist::default();
        assert!(queue.restore_rows(&mut list, Vec::new()));
        side.wait(list.current().unwrap().clone(), position);
        (side, Some((list, position)))
    }

    /// Closed 77.5 seconds into the first page.
    fn closed_in_a_page() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let (mut side, none) = start(dir.path());
        assert!(none.is_none());
        let list = pages();
        let playing = FrontQueue {
            position: Some(77.5),
            ..front(&list, list.current())
        };
        quit(&mut side, &playing);
        dir
    }

    #[test]
    fn a_page_waits_for_play_through_starts_and_failures_and_keeps_its_place() {
        let dir = closed_in_a_page();
        // Nobody pressed Play.
        let (mut side, shown) = start(dir.path());
        let (list, position) = shown.unwrap();
        assert_eq!((position, list.len()), (77.5, 2));
        quit(&mut side, &front(&list, None));

        // Play, and YouTube does not give it.
        let (mut side, shown) = start(dir.path());
        let (list, _) = shown.unwrap();
        let row = list.current().unwrap();
        side.page_opens(true);
        side.cancel(); // every open does that
        side.page_opens(false);
        assert!(side.waits_for_play(row));
        assert_eq!(side.place_of(row), Some(77.5));
        assert_eq!(
            queue_resume::latest(dir.path()),
            Some(Slot::YouTube),
            "a crash"
        );
        quit(&mut side, &front(&list, Some(row)));

        // Then it plays, on to the next page.
        let (mut side, shown) = start(dir.path());
        let (mut list, position) = shown.unwrap();
        assert_eq!(position, 77.5);
        side.page_plays();
        assert!(!side.waits_for_play(&url(PAGE)));
        assert_eq!(queue_resume::latest(dir.path()), None);
        list.set_current_index(1);
        let playing = FrontQueue {
            position: Some(5.0),
            ..front(&list, list.current())
        };
        quit(&mut side, &playing);
        let (list, position) = start(dir.path()).1.unwrap();
        assert_eq!((position, list.current_index()), (5.0, Some(1)));
    }

    #[test]
    fn a_slow_sync_at_quit_keeps_the_latest_up_next() {
        let dir = closed_in_a_page();
        let mut list = pages();
        assert!(list.reorder(1, 0));
        let queue = ResumeQueue::capture(&list, 42.0).unwrap();
        let (release, held) = mpsc::channel::<()>();
        let deadline = Instant::now() + Duration::from_millis(1500);
        let result = save_with_sync(
            dir.path(),
            &queue,
            deadline,
            &Mutex::default(),
            Fingerprint::of,
            move |file| {
                let _ = held.recv_timeout(Duration::from_secs(2));
                file.sync_all()
            },
        );
        drop(release);
        let (restored, position) = start(dir.path()).1.unwrap();
        assert_eq!((restored.current_index(), position), (Some(1), 42.0));
        assert_eq!(restored.items(), list.items());
        result.unwrap();
    }

    #[test]
    fn a_disk_that_is_silent_at_the_quit_leaves_time_to_write_the_queue() {
        let shelf = shelf();
        queue_resume::clear(shelf.profile.path()).unwrap();
        // On a busy host the write itself can take the half that is left for it. It is not given
        // more time than a quit has, but another try: a disk that took all of it takes it each time.
        let mut silent = Vec::new();
        let written = (0..10).any(|_| {
            let (ends, over) = mpsc::channel::<()>();
            silent.push(ends);
            let ask = move |_: &Path| {
                let _ = over.recv();
                Ok(None)
            };
            let deadline = Instant::now() + Duration::from_secs(4);
            let (profile, taken_back) = (shelf.profile.path(), Mutex::default());
            match save(profile, &shelf.queue, deadline, &taken_back, ask) {
                Ok(()) => true,
                Err(error) => {
                    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut, "{error}");
                    false
                }
            }
        });
        assert!(written, "written before the player ends");
        assert_eq!(shelf.next(), ["one.mkv", "two.mkv"]);
        drop(silent);
    }

    #[test]
    fn what_ends_after_the_quit_does_not_cost_the_queue_that_was_saved() {
        // A page of the last start waits. It is parked under a song, or was put away for a
        // private session, when the player closes.
        type Before = fn(&mut ShellQueueResume);
        let befores: [Before; 2] = [
            |side| side.set_aside(),
            |side| {
                side.set_private(true);
                side.hold();
                side.give_back(url(PAGE), 30.0, false);
            },
        ];
        type After = fn(&mut ShellQueueResume);
        let afters: [After; 4] = [
            ShellQueueResume::discard_kept,
            ShellQueueResume::discard_held,
            ShellQueueResume::cancel,
            |side| {
                side.set_private(false);
                side.page_plays();
            },
        ];
        let list = pages();
        for before in befores {
            for after in afters {
                let dir = closed_in_a_page();
                let (mut side, read) = start(dir.path());
                assert!(read.is_some());
                side.wait(url(PAGE), 30.0);
                before(&mut side);
                side.wait(url(PAGE), 30.0);
                quit(&mut side, &front(&list, None));
                after(&mut side);
                side.forget_saved(&url("https://example.test/song"));
                assert!(start(dir.path()).1.is_some(), "the queue is gone");
            }
        }
    }

    #[test]
    fn a_queue_that_waits_while_a_folder_is_read_is_known_by_its_rows_at_the_quit() {
        for (gone, comes_back) in [(NEXT, false), ("https://example.test/other", true)] {
            let dir = closed_in_a_page();
            let (mut side, shown) = start(dir.path());
            let (list, _) = shown.unwrap();
            let reading = FrontQueue {
                playlist: None,
                ..front(&list, None)
            };
            quit(&mut side, &reading);
            side.kept_rows(&list);
            side.forget_saved(&url(gone));
            assert_eq!(start(dir.path()).1.is_some(), comes_back, "{gone}");
        }
    }

    /// #1650: the disk of the last film is silent at the start.
    /// A queue of two films, the second one in front.
    struct Shelf {
        _films: tempfile::TempDir,
        profile: tempfile::TempDir,
        films: [PathBuf; 2],
        queue: ResumeQueue,
    }

    fn shelf() -> Shelf {
        let films = tempfile::tempdir().unwrap();
        let paths = ["one.mkv", "two.mkv"].map(|name| films.path().join(name));
        for path in &paths {
            std::fs::write(path, b"fixture").unwrap();
        }
        let rows = paths.clone().map(PlaylistItem::Local);
        let list = Playlist::from_items(rows.to_vec(), Some(&rows[1]), false);
        let shelf = Shelf {
            _films: films,
            profile: tempfile::tempdir().unwrap(),
            queue: ResumeQueue::capture(&list, 30.0).unwrap(),
            films: paths,
        };
        shelf.save();
        shelf
    }

    impl Shelf {
        fn save(&self) {
            queue_resume::save(self.profile.path(), &self.queue).unwrap();
        }

        fn on_disk(&self) -> bool {
            queue_resume::latest(self.profile.path()).is_some()
        }

        /// The names of the films that the next start shows.
        fn next(&self) -> Vec<String> {
            let queue = queue_resume::take(self.profile.path()).unwrap();
            let entries = queue.map(|queue| queue.entries).unwrap_or_default();
            let name = |entry: &queue_resume::Entry| {
                let name = entry.local_path()?.file_name()?;
                Some(name.to_string_lossy().into_owned())
            };
            entries.iter().filter_map(name).collect()
        }

        /// A start whose disk does not answer until the test does.
        fn silent(&self) -> (ShellQueueResume, mpsc::Sender<Option<ResumeQueue>>) {
            let (document, _) = queue_resume::claim(self.profile.path()).unwrap().unwrap();
            let (answer, pending) = mpsc::channel();
            let mut side = ShellQueueResume {
                profile: Some(self.profile.path().to_owned()),
                pending: Some(pending),
                unshown: vec![document],
                ..ShellQueueResume::default()
            };
            side.player_ready();
            (side, answer)
        }
    }

    fn idle(playlist: &Playlist) -> FrontQueue<'_> {
        front(playlist, None)
    }

    type Act = fn(&mut ShellQueueResume);
    const PRIVATE: Act = |side| {
        side.hold();
        side.set_private(true);
    };
    const PUBLIC: Act = |side| side.set_private(false);

    #[test]
    fn slow_profile_checkpoint_does_not_block_or_undo_clear_history() {
        let shelf = shelf();
        let mut side = ShellQueueResume::default();
        side.launch(Some(shelf.profile.path()), true, false, true);
        let rows = shelf.films.clone().map(PlaylistItem::Local);
        let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
        let start = Instant::now();
        assert!(side.hold_local_with_sync(&front_at(&list, 37.0), |file| {
            thread::sleep(Duration::from_millis(1200));
            file.sync_all()
        }));
        let elapsed = start.elapsed();
        eprintln!("hold_local elapsed {elapsed:?}");
        assert!(elapsed < Duration::from_secs(1));
        side.set_private(true);
        let writer = side.checkpoint.as_mut().unwrap().writer.take().unwrap();
        side.discard_held();
        writer.join().unwrap();
        assert!(!side.has_public_local());
        assert!(!shelf.on_disk());
    }

    #[test]
    fn a_late_checkpoint_respects_a_newer_save_and_the_quit_deadline() {
        for newer in [true, false] {
            let shelf = shelf();
            let mut side = ShellQueueResume::default();
            side.launch(Some(shelf.profile.path()), true, false, true);
            let rows = shelf.films.clone().map(PlaylistItem::Local);
            let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            let (release, wait) = mpsc::channel();
            let front = front_at(&list, 37.0);
            assert!(side.hold_local_with_sync(&front, move |file| {
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
                file.sync_all()
            }));
            side.set_private(true);
            let writer = if newer {
                shelf.save();
                side.checkpoint.as_mut().unwrap().writer.take().unwrap()
            } else {
                let private = FrontQueue {
                    private_session: true,
                    ..front
                };
                side.quit(&private, Duration::ZERO).unwrap()
            };
            release.send(()).unwrap();
            writer.join().unwrap();
            if newer {
                side.discard_held();
                let other = queue_resume::take(shelf.profile.path()).unwrap().unwrap();
                assert_eq!(other.current_source(&[]), Some(rows[1].clone()));
            } else {
                assert!(!shelf.on_disk());
            }
        }
    }

    /// The player closes in a private session, and the disk takes five seconds for the queue from before it.
    #[test]
    fn a_held_queue_outlives_a_close_in_private_on_a_slow_disk() {
        // What a close waited before, and what it waits now.
        let closes = [(1500, false), (7000, true)].map(|(grace, kept)| {
            thread::spawn(move || {
                let shelf = shelf();
                let mut side = ShellQueueResume::default();
                side.launch(Some(shelf.profile.path()), true, false, true);
                let rows = shelf.films.clone().map(PlaylistItem::Local);
                let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
                let front = front_at(&list, 37.0);
                assert!(side.hold_local_with_sync(&front, |file| {
                    thread::sleep(Duration::from_secs(5));
                    file.sync_all()
                }));
                side.hold();
                side.set_private(true);
                let private = FrontQueue {
                    private_session: true,
                    ..front
                };
                let (deadline, probe) = (Duration::from_millis(grace), Duration::from_millis(750));
                let writer =
                    side.quit_after_flush(&private, Instant::now() + deadline, probe, false);
                writer.expect("the shell waits for it").join().unwrap();
                assert_eq!(shelf.on_disk(), kept, "{grace} ms");
                if kept {
                    let queue = queue_resume::take(shelf.profile.path()).unwrap().unwrap();
                    assert_eq!(queue.current_source(&[]), Some(rows[0].clone()));
                    assert_eq!(queue.position, 37.0);
                }
            })
        });
        for close in closes {
            close.join().unwrap();
        }
    }

    fn sign_out_and_restart(
        resume_enabled: bool,
        preparing: bool,
        playing_film: bool,
        shuffled: bool,
    ) {
        let shelf = shelf();
        let profile = shelf.profile.path();
        let mut side = ShellQueueResume::default();
        side.launch(Some(profile), true, false, resume_enabled);
        let rows = shelf.films.clone().map(PlaylistItem::Local);
        let reference = JellyfinRef {
            profile: "a".repeat(64),
            item: "6f9619ff-8b86-4011-b42d-00c04fc964ff".parse().unwrap(),
            edition: "edition-1".to_owned(),
        };
        let film = "okpjellyfin://1/Jellyfin.mkv";
        let waiting = url(&reference.unavailable_row());
        let stream = url(film);
        if playing_film {
            let waiting_list = Playlist::from_items(vec![waiting.clone()], Some(&waiting), false);
            let asked = side.jellyfin_rows_since(&waiting_list, Some(&reference.profile), &[]);
            side.answered(&asked, vec![film.to_owned()], &waiting_list)
                .unwrap();
        }
        let mut list = Playlist::from_items(
            vec![
                rows[0].clone(),
                if playing_film {
                    stream.clone()
                } else {
                    waiting
                },
                rows[1].clone(),
            ],
            Some(if playing_film { &stream } else { &rows[1] }),
            false,
        );
        if shuffled {
            // The film is last in playback order, so withdraw must wrap to A.
            list.restore_shuffle(if playing_film {
                vec![0, 2, 1]
            } else {
                vec![2, 1, 0]
            });
        }
        list.set_repeat(crate::playlist::RepeatMode::One);

        let front = FrontQueue {
            resume_enabled,
            ..front_at(&list, 42.0)
        };

        let (release, wait) = mpsc::channel();
        let (started, blocked) = mpsc::channel();
        let old_writer = if preparing {
            assert!(side.hold_local_with_sync(&front, move |file| {
                started.send(()).unwrap();
                wait.recv_timeout(WAIT).unwrap();
                file.sync_all()
            }));
            blocked.recv_timeout(WAIT).unwrap();
            side.checkpoint.as_mut().unwrap().writer.take()
        } else {
            assert!(side.hold_local(&front));
            if let Some(checkpoint) = &mut side.checkpoint {
                checkpoint.writer.take().unwrap().join().unwrap();
                assert!(shelf.on_disk());
                assert_eq!(queue_resume::all_unshown(profile).len(), 1);
            }
            None
        };

        side.set_private(true);
        side.forget_jellyfin_checkpoint(true);
        if let Some(writer) = old_writer {
            release.send(()).unwrap();
            writer.join().unwrap();
        }
        if !resume_enabled && playing_film {
            assert_eq!(std::fs::read_dir(profile).unwrap().count(), 0);
            side.set_private(false);
            assert!(side.returns_local(), "the successor must reopen");
            let queue = side.take_public_jellyfin().unwrap();
            assert_eq!(queue.position, 0.0);
            let mut list = Playlist::default();
            assert!(queue.restore(&mut list));
            assert_eq!(list.items(), rows);
            assert_eq!(list.current_index(), Some(usize::from(!shuffled)));
            assert_eq!(list.shuffled_order(), shuffled.then_some([0, 1].as_slice()));
            assert_eq!(list.repeat(), crate::playlist::RepeatMode::One);
            return;
        }
        quit(
            &mut side,
            &FrontQueue {
                private_session: true,
                position: Some(99.0),
                ..front
            },
        );
        drop(side);

        if !resume_enabled {
            assert_eq!(std::fs::read_dir(profile).unwrap().count(), 0);
        }
        for file in std::fs::read_dir(profile).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            let document = String::from_utf8_lossy(&bytes);
            assert!(!document.contains("okpjellyfin"));
            assert!(!document.contains("jellyfin"));
        }

        let mut restarted = ShellQueueResume::default();
        restarted.launch(Some(profile), false, false, true);
        restarted.player_ready();
        let deadline = Instant::now() + WAIT;
        let restored = loop {
            if let Some(queue) = restarted.take() {
                break Some(queue);
            }
            if !restarted.is_reading() {
                break None;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        };
        if resume_enabled {
            let restored = restored.expect("the local queue resumes after private quit");
            assert_eq!(restored.position, if playing_film { 0.0 } else { 42.0 });
            let mut list = Playlist::default();
            assert!(restored.restore_rows(&mut list, Vec::new()));
            assert_eq!(list.items(), rows);
            assert_eq!(list.repeat(), crate::playlist::RepeatMode::One);
            assert_eq!(
                list.current_index(),
                Some(usize::from(!playing_film || !shuffled))
            );
            let order = if playing_film { [0, 1] } else { [1, 0] };
            assert_eq!(list.shuffled_order(), shuffled.then_some(order.as_slice()));
        } else {
            assert!(restored.is_none());
        }
    }

    #[test]
    fn private_sign_out_restart_preserves_the_published_local_queue() {
        sign_out_and_restart(true, false, false, true);
    }

    #[test]
    fn private_sign_out_restart_preserves_the_local_queue_with_a_pending_write() {
        sign_out_and_restart(true, true, false, true);
    }

    #[test]
    fn private_sign_out_restart_leaves_no_file_when_resume_is_off() {
        sign_out_and_restart(false, false, false, true);
    }

    #[test]
    fn private_sign_out_from_playing_film_published_linear() {
        sign_out_and_restart(true, false, true, false);
    }

    #[test]
    fn private_sign_out_from_playing_film_published_shuffled() {
        sign_out_and_restart(true, false, true, true);
    }

    #[test]
    fn private_sign_out_from_playing_film_preparing_linear() {
        sign_out_and_restart(true, true, true, false);
    }

    #[test]
    fn private_sign_out_from_playing_film_preparing_shuffled() {
        sign_out_and_restart(true, true, true, true);
    }

    #[test]
    fn private_sign_out_from_playing_film_resume_off_linear() {
        sign_out_and_restart(false, false, true, false);
    }

    #[test]
    fn private_sign_out_from_playing_film_resume_off_shuffled() {
        sign_out_and_restart(false, false, true, true);
    }

    #[test]
    fn private_local_queue_only_reopens_when_displaced() {
        let actions: [Option<Act>; 3] = [
            None,
            Some(ShellQueueResume::leaves),
            Some(ShellQueueResume::replaces),
        ];
        for action in actions {
            let shelf = shelf();
            let mut side = ShellQueueResume::default();
            side.launch(Some(shelf.profile.path()), true, false, true);
            let rows = shelf.films.clone().map(PlaylistItem::Local);
            let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            assert!(side.hold_local(&front_at(&list, 42.0)));
            side.set_private(true);
            if let Some(checkpoint) = &mut side.checkpoint {
                checkpoint.writer.take().unwrap().join().unwrap();
            }
            assert!(shelf.on_disk());
            if let Some(change) = action {
                change(&mut side);
            }
            side.set_private(false);
            assert_eq!(side.returns_local(), action.is_some());
            assert_eq!(side.take_public_local().unwrap().reopen, action.is_some());
            assert!(!side.has_public_local());
            assert!(!shelf.on_disk());
        }
    }

    #[test]
    fn private_local_queue_late_trash_removes_only_the_file_after_quit() {
        for current_removed in [false, true] {
            let shelf = shelf();
            let mut side = ShellQueueResume::default();
            side.launch(Some(shelf.profile.path()), true, false, true);
            let rows = shelf.films.clone().map(PlaylistItem::Local);
            let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            let (release, wait) = mpsc::channel();
            let (started, blocked) = mpsc::channel();
            let mut front = front_at(&list, 42.0);
            assert!(side.hold_local_with_sync(&front, move |file| {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                file.sync_all()
            }));
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            side.set_private(true);
            front.private_session = true;
            let writer = side.quit(&front, Duration::from_secs(10)).unwrap();
            let start = Instant::now();
            let index = usize::from(!current_removed);
            let edit = side.saved_without(&shelf.films[index]);
            assert!(start.elapsed() < Duration::from_secs(1));
            release.send(()).unwrap();
            edit.expect("the private checkpoint is also saved at quit")();
            writer.join().unwrap();
            assert_eq!(
                shelf.next(),
                [if current_removed {
                    "two.mkv"
                } else {
                    "one.mkv"
                }]
            );
        }
    }

    #[test]
    fn private_jellyfin_checkpoint_loses_trashed_local_row_after_quit() {
        let shelf = shelf();
        let profile = shelf.profile.path();
        queue_resume::clear(profile).unwrap();
        let mut side = ShellQueueResume::default();
        side.launch(Some(profile), true, false, true);
        let reference = JellyfinRef {
            profile: "a".repeat(64),
            item: uuid::Uuid::from_u128(1),
            edition: "edition-1".to_owned(),
        };
        let waiting = url(&reference.unavailable_row());
        let rows = shelf.films.clone().map(PlaylistItem::Local);
        let list = Playlist::from_items(
            vec![waiting.clone(), rows[0].clone(), rows[1].clone()],
            Some(&waiting),
            false,
        );
        let queue = ResumeQueue::capture_waiting(&list, 42.0).unwrap();
        side.checkpoint = Some(
            ShellQueueResume::checkpoint(profile, &queue, true, std::fs::File::sync_all).unwrap(),
        );
        side.public_jellyfin = Some(queue);
        side.set_private(true);
        let front = FrontQueue {
            private_session: true,
            ..front_at(&list, 42.0)
        };
        side.quit(&front, WAIT).unwrap().join().unwrap();

        side.saved_without(&shelf.films[0])
            .expect("checkpoint must be edited")();
        let queue = queue_resume::waiting(profile, queue_resume::latest(profile).unwrap())
            .unwrap()
            .unwrap()
            .read()
            .unwrap()
            .unwrap();
        assert_eq!(queue.jellyfin_refs(), vec![reference]);
        assert_eq!(queue.position, 42.0);
        assert_eq!(
            queue
                .entries
                .iter()
                .filter_map(|entry| entry.local_path())
                .collect::<Vec<_>>(),
            [shelf.films[1].as_path()]
        );
    }

    #[test]
    fn jellyfin_sign_out_removes_saved_viewers() {
        let profile = tempfile::tempdir().unwrap();
        let mut side = ShellQueueResume::default();
        side.launch(Some(profile.path()), true, false, true);
        let viewers = profile.path().join("queue-resume-viewers.json");
        std::fs::write(&viewers, "{}").unwrap();
        side.forget_jellyfin_checkpoint(true);
        assert!(!viewers.exists());
    }

    #[test]
    fn private_local_queue_keeps_a_newer_document_and_respects_resume_off() {
        for resume_enabled in [false, true] {
            let shelf = shelf();
            let profile = shelf.profile.path();
            let mut side = ShellQueueResume::default();
            side.launch(Some(profile), true, false, resume_enabled);
            let rows = shelf.films.clone().map(PlaylistItem::Local);
            let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            assert!(side.hold_local(&FrontQueue {
                resume_enabled,
                ..front_at(&list, 42.0)
            }));
            side.set_private(true);
            if let Some(checkpoint) = &mut side.checkpoint {
                checkpoint.writer.take().unwrap().join().unwrap();
            }
            assert_eq!(shelf.on_disk(), resume_enabled);
            assert!(side.take_public_local().is_none());
            side.leaves();
            shelf.save(); // another window closed
            side.set_private(false);
            let public = side.take_public_local().unwrap();
            assert_eq!(public.position, 42.0);
            assert_eq!(public.playlist.current().cloned(), Some(rows[0].clone()));
            assert!(side.take_public_local().is_none());
            let other = queue_resume::take(profile).unwrap().unwrap();
            assert_eq!(other.current_source(&[]), Some(rows[1].clone()));
        }
    }

    #[test]
    fn a_queue_that_nobody_has_seen_stays_until_something_replaces_or_forgets_it() {
        let cases: [(&str, &[Act], bool); 14] = [
            ("nothing", &[], true),
            ("a private session", &[PRIVATE, PUBLIC], true),
            (
                "a choice that opens nothing",
                &[|side| side.leave_unread()],
                true,
            ),
            ("something opens", &[|side| side.cancel()], false),
            (
                "something opens after such a choice",
                &[|side| side.leave_unread(), |side| side.cancel()],
                false,
            ),
            (
                "something opens in a private session",
                &[PRIVATE, |side| side.cancel(), PUBLIC],
                true,
            ),
            (
                "something opens after a private session",
                &[PRIVATE, PUBLIC, |side| side.cancel()],
                false,
            ),
            (
                "History loses a row",
                &[|side| side.discard_unread()],
                false,
            ),
            ("History is cleared", &[|side| side.discard_kept()], false),
            (
                "History is cleared in a private session",
                &[PRIVATE, |side| side.discard_kept()],
                false,
            ),
            (
                "History is cleared after such a choice",
                &[|side| side.leave_unread(), |side| side.discard_kept()],
                false,
            ),
            (
                "another file goes to the Trash",
                &[|side| side.file_left(Path::new("/media/other.mkv"))],
                true,
            ),
            (
                "the same in a private session",
                &[PRIVATE, |side| {
                    side.file_left(Path::new("/media/other.mkv"))
                }],
                true,
            ),
            (
                "its disk fails",
                &[|side| assert_eq!(side.take(), None)],
                true,
            ),
        ];
        for (what, acts, stays) in cases {
            let shelf = shelf();
            let (mut side, answer) = shelf.silent();
            // A reader whose disk has failed says nothing.
            let answer = (what != "its disk fails").then_some(answer);
            for act in acts {
                act(&mut side);
            }
            assert_eq!(
                shelf.on_disk(),
                stays,
                "{what}: as when the player crashes now"
            );
            let empty = Playlist::default();
            for private_session in [true, false] {
                let front = FrontQueue {
                    private_session,
                    ..idle(&empty)
                };
                assert!(side.quit(&front, WAIT).is_none(), "{what}: it waits");
                assert_eq!(shelf.on_disk(), stays, "{what}, private {private_session}");
            }
            drop(answer);
            let expected: &[&str] = if stays { &["one.mkv", "two.mkv"] } else { &[] };
            assert_eq!(shelf.next(), expected, "{what}");
        }

        // Resuming is switched off.
        let shelf = shelf();
        let (mut side, _answer) = shelf.silent();
        let empty = Playlist::default();
        let front = FrontQueue {
            resume_enabled: false,
            ..idle(&empty)
        };
        side.quit(&front, WAIT);
        assert!(!shelf.on_disk());
    }

    #[test]
    fn a_start_in_a_private_session_shows_nothing_and_leaves_what_a_public_open_replaces() {
        for opens in [false, true] {
            let shelf = shelf();
            let mut side = ShellQueueResume::default();
            side.launch(Some(shelf.profile.path()), true, true, true);
            side.player_ready();
            assert!(!side.is_reading() && side.take().is_none());
            side.cancel(); // what is opened in the session
            assert!(shelf.on_disk());
            side.set_private(false);
            if opens {
                side.cancel();
                assert!(!shelf.on_disk(), "as when the player crashes now");
            }
            let empty = Playlist::default();
            side.quit(&idle(&empty), WAIT);
            assert_eq!(shelf.on_disk(), !opens);
        }
    }

    #[test]
    fn the_document_goes_when_its_queue_is_taken_and_before_anything_opens() {
        let shelf = shelf();
        let (mut side, answer) = shelf.silent();
        assert_eq!(side.take(), None);
        answer.send(Some(shelf.queue.clone())).unwrap();
        assert!(shelf.on_disk(), "nobody has seen it");
        assert_eq!(side.take(), Some(shelf.queue.clone()));
        assert!(!shelf.on_disk());

        // One that nobody can use goes too, and one that was saved since does not.
        for (saved_since, answered) in [(false, None), (true, Some(shelf.queue.clone()))] {
            shelf.save();
            let (mut side, answer) = shelf.silent();
            if saved_since {
                shelf.save();
            }
            answer.send(answered).unwrap();
            assert_eq!(side.take(), None);
            assert_eq!(shelf.on_disk(), saved_since);
        }
    }

    /// A shell that tells what goes from what replaces.
    #[test]
    fn what_a_private_session_opened_goes_without_the_queue_that_nobody_has_seen() {
        let leaves: Act = |side| side.leaves();
        let replaces: Act = |side| side.replaces();
        let cases: [(&str, &[Act], bool); 8] = [
            ("an empty window is closed", &[leaves], true),
            (
                "History loses a row after a choice that opened nothing",
                &[|side| side.leave_unread(), |side| side.discard_unread()],
                false,
            ),
            (
                "a choice opens nothing, and the window is closed",
                &[|side| side.leave_unread(), leaves],
                true,
            ),
            (
                "a film of a private session is closed after it",
                &[PRIVATE, leaves, replaces, PUBLIC, leaves],
                true,
            ),
            ("something opens", &[leaves, replaces], false),
            (
                "something opens after such a choice",
                &[|side| side.leave_unread(), leaves, replaces],
                false,
            ),
            (
                "something opens after a private session",
                &[PRIVATE, PUBLIC, leaves, replaces, |side| side.let_go()],
                false,
            ),
            (
                "History is cleared",
                &[leaves, |side| side.discard_kept()],
                false,
            ),
        ];
        for (what, acts, stays) in cases {
            let empty = Playlist::default();
            let shelf = shelf();
            let (mut side, _answer) = shelf.silent();
            for act in acts {
                act(&mut side);
            }
            assert_eq!(shelf.on_disk(), stays, "{what}");
            side.quit(&idle(&empty), WAIT);
            assert_eq!(shelf.on_disk(), stays, "{what}, and the player is closed");

            // One that waits for Play once it is shown.
            let dir = closed_in_a_page();
            let on_disk = || queue_resume::latest(dir.path()).is_some();
            let mut side = ShellQueueResume::default();
            side.launch(Some(dir.path()), false, false, true);
            for act in acts {
                act(&mut side);
            }
            assert_eq!(on_disk(), stays, "{what}: a page");
            side.quit(&idle(&empty), WAIT);
            assert_eq!(on_disk(), stays, "{what}: a page, and the player is closed");
        }

        // Its queue is on screen: closed, it does not come back.
        let dir = closed_in_a_page();
        let (mut side, shown) = start(dir.path());
        assert!(shown.is_some());
        side.leaves();
        assert_eq!(queue_resume::latest(dir.path()), None);
    }

    #[test]
    fn a_private_failure_card_is_not_a_move_away_from_an_unseen_queue() {
        let shelf = shelf();
        let (mut side, _answer) = shelf.silent();
        PRIVATE(&mut side);
        for _ in 0..2 {
            side.leaves();
            side.opens(url(PAGE), 0.0);
        }
        PUBLIC(&mut side);
        quit(&mut side, &idle(&Playlist::default()));
        assert_eq!(shelf.next(), ["one.mkv", "two.mkv"]);
    }

    /// Windows, while a virus scanner has the document open.
    #[test]
    fn a_document_that_cannot_be_taken_away_at_the_start_is_there_for_the_next_one() {
        use crate::queue_resume::tests::HELD;

        let trash: Act = |side| side.file_left(Path::new("/media/other.mkv"));
        let cases: [(&str, &[Act], bool); 5] = [
            ("the quit", &[], true),
            ("another file goes to the Trash", &[trash], true),
            ("History is cleared", &[|side| side.discard_kept()], false),
            ("something opens", &[|side| side.cancel()], false),
            (
                "something opens in a private session",
                &[PRIVATE, |side| side.cancel()],
                true,
            ),
        ];
        for (what, acts, stays) in cases {
            for (released_late, opened) in [(false, true), (true, true), (false, false)] {
                let shelf = shelf();
                let mut side = ShellQueueResume::default();
                if opened {
                    let (silent, answer) = shelf.silent();
                    side = silent;
                    answer.send(Some(shelf.queue.clone())).unwrap();
                    HELD.set(true);
                } else {
                    HELD.set(true);
                    side.launch(Some(shelf.profile.path()), false, false, true);
                    side.player_ready();
                }
                assert_eq!(side.take(), None, "{what}: it would come twice");
                assert!(!side.is_reading() && shelf.on_disk());
                HELD.set(released_late);
                for act in acts {
                    act(&mut side);
                }
                HELD.set(false);
                let empty = Playlist::default();
                // A quit in a private session writes nothing and forgets nothing.
                let front = FrontQueue {
                    private_session: released_late,
                    ..idle(&empty)
                };
                side.quit(&front, WAIT);
                let expected: &[&str] = if stays { &["one.mkv", "two.mkv"] } else { &[] };
                assert_eq!(shelf.next(), expected, "{what}, {released_late}");
            }
        }
    }

    /// Windows, while a virus scanner has the document open that was just written.
    #[test]
    fn a_document_that_is_held_once_a_file_has_left_it_is_still_known_as_this_one() {
        use crate::queue_resume::tests::{HELD, HELD_ONCE_WRITTEN};

        for what in ["shown", "cleared", "closed"] {
            let shelf = shelf();
            let (mut side, answer) = shelf.silent();
            HELD_ONCE_WRITTEN.set(true);
            side.file_left(&shelf.films[0]);
            assert!(HELD.replace(false), "it was not written");
            HELD_ONCE_WRITTEN.set(false);
            match what {
                "shown" => {
                    answer.send(Some(shelf.queue.clone())).unwrap();
                    let queue = side.take().expect("the other film");
                    assert_eq!(queue.entries, shelf.queue.entries[1..]);
                    assert!(!shelf.on_disk());
                }
                "cleared" => {
                    side.discard_kept();
                    assert!(!shelf.on_disk(), "it would come back once");
                }
                _ => {
                    side.quit(&idle(&Playlist::default()), WAIT);
                    assert_eq!(shelf.next(), ["two.mkv"]);
                }
            }
        }
    }

    /// Windows, while a virus scanner has the document open.
    #[test]
    fn the_rows_of_a_file_in_the_trash_leave_a_held_document_later() {
        use crate::queue_resume::tests::HELD;

        for private_session in [false, true] {
            let shelf = shelf();
            let (mut side, _answer) = shelf.silent();
            HELD.set(true);
            side.file_left(&shelf.films[0]);
            HELD.set(false);
            let empty = Playlist::default();
            let front = FrontQueue {
                private_session,
                ..idle(&empty)
            };
            side.quit(&front, WAIT);
            assert_eq!(shelf.next(), ["two.mkv"]);

            // The queue waits for Play. The next file that goes to the Trash tries again too.
            for quits in [false, true] {
                let film = PlaylistItem::Local(shelf.films[0].clone());
                let list = Playlist::from_items(vec![url(PAGE), film], Some(&url(PAGE)), false);
                let profile = tempfile::tempdir().unwrap();
                let (mut side, _) = start(profile.path());
                quit(&mut side, &front_at(&list, 77.5));
                let (mut side, shown) = start(profile.path());
                assert_eq!(shown.unwrap().0.items().len(), 2);
                HELD.set(true);
                side.file_left(&shelf.films[0]);
                HELD.set(false);
                if quits {
                    // The shell has taken the film out of the queue on screen.
                    let page = Playlist::from_items(vec![url(PAGE)], Some(&url(PAGE)), false);
                    let waits = FrontQueue {
                        private_session,
                        ..idle(&page)
                    };
                    side.quit(&waits, WAIT);
                } else {
                    side.file_left(Path::new("/media/other.mkv"));
                }
                let (_, shown) = start(profile.path());
                assert_eq!(shown.unwrap().0.items(), [url(PAGE)], "{quits}");
            }
        }
    }

    /// Windows: an older document was held at the last quit and at this start.
    #[test]
    fn a_file_in_the_trash_makes_no_older_document_the_newest() {
        use crate::queue_resume::tests::{HELD, WAITS};

        let shelf = shelf();
        let film = PlaylistItem::Local(shelf.films[0].clone());
        for released in [true, false] {
            let dir = closed_in_a_page();
            let (jellyfin, page) = (
                dir.path().join("queue-resume-jellyfin.json"),
                dir.path().join("queue-resume-youtube.json"),
            );
            let title = JellyfinRef {
                profile: "a".repeat(64),
                item: uuid::Uuid::from_u128(3),
                edition: "cut".into(),
            };
            let title = url(&title.unavailable_row());
            let list = Playlist::from_items(vec![title.clone(), film.clone()], Some(&title), false);
            let queue = ResumeQueue::capture_waiting(&list, 5.0).unwrap();
            let before = std::time::SystemTime::now() - Duration::from_secs(3600);
            queue_resume::prepare_in(dir.path(), Slot::Jellyfin, &queue)
                .unwrap()
                .commit()
                .unwrap();
            let file = std::fs::File::options()
                .write(true)
                .open(&jellyfin)
                .unwrap();
            file.set_modified(before).unwrap();
            drop(file);
            assert_eq!(queue_resume::latest(dir.path()), Some(Slot::YouTube));

            let mut side = ShellQueueResume {
                profile: Some(dir.path().to_owned()),
                kept: true,
                ..ShellQueueResume::default()
            };
            HELD.set(true);
            side.remove([Slot::Jellyfin]); // as the start does it
            HELD.set(!released);
            WAITS.set(0);
            side.file_left(&shelf.films[0]);
            HELD.set(false);
            // Only the page is waited for: the other one goes whole.
            assert_eq!(WAITS.get(), if released { 0 } else { TRIED });
            let modified = |path: &Path| {
                path.symlink_metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
            };
            if released {
                assert!(!jellyfin.exists(), "it was let go by then");
            } else {
                assert_eq!(modified(&jellyfin), Some(before));
            }
            // An empty window in a private session: nothing is written.
            side.set_private(true);
            let empty = Playlist::default();
            let front = FrontQueue {
                private_session: true,
                ..idle(&empty)
            };
            side.quit(&front, WAIT);
            assert!(!jellyfin.exists() && page.exists());
            let (_, shown) = start(dir.path());
            assert_eq!(shown.unwrap().0.current(), Some(&url(PAGE)));
        }
    }

    #[test]
    fn a_document_that_loses_a_row_stays_as_old_as_it_is() {
        let shelf = shelf();
        let path = shelf.profile.path().join("queue-resume.json");
        let before = std::time::SystemTime::now() - Duration::from_secs(3600);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(before).unwrap();
        drop(file);
        let (mut side, answer) = shelf.silent();
        side.file_left(&shelf.films[0]);
        let modified = path.symlink_metadata().unwrap().modified().unwrap();
        assert_eq!(modified, before);
        answer.send(Some(shelf.queue.clone())).unwrap();
        assert!(
            side.take().is_some() && !shelf.on_disk(),
            "it is still this one"
        );
    }

    /// Windows: the window stands still while the player waits for a document.
    #[test]
    fn a_held_document_is_waited_for_once() {
        use crate::queue_resume::tests::{HELD, WAITS};

        let count = |act: &mut dyn FnMut()| {
            WAITS.set(0);
            act();
            WAITS.get()
        };
        let films: Vec<PathBuf> = (0..5)
            .map(|n| PathBuf::from(format!("/media/{n}.mkv")))
            .collect();
        let empty = Playlist::default();
        let shelf = shelf();
        let (mut side, _answer) = shelf.silent();
        HELD.set(true);
        assert_eq!(count(&mut || side.file_left(&films[0])), TRIED);
        for film in &films[1..] {
            assert_eq!(
                count(&mut || side.file_left(film)),
                0,
                "it was refused before"
            );
        }
        assert_eq!(count(&mut || drop(side.quit(&idle(&empty), WAIT))), 0);
        HELD.set(false);
        assert_eq!(shelf.next(), ["one.mkv", "two.mkv"]);

        // One that must not come back.
        shelf.save();
        let (mut side, _answer) = shelf.silent();
        HELD.set(true);
        assert_eq!(count(&mut || side.cancel()), TRIED);
        assert_eq!(count(&mut || side.cancel()), 0);
        assert_eq!(count(&mut || drop(side.quit(&idle(&empty), WAIT))), 0);
        HELD.set(false);
        assert!(shelf.on_disk(), "it could not be removed");

        // Every file has left at once, as soon as it is let go.
        shelf.save();
        let (mut side, _answer) = shelf.silent();
        HELD.set(true);
        for film in [&films[0], &shelf.films[0], &films[1]] {
            side.file_left(film);
        }
        HELD.set(false);
        side.file_left(&films[2]);
        assert_eq!(shelf.next(), ["two.mkv"]);
    }

    /// Windows, while a virus scanner has the document open.
    #[test]
    fn a_held_document_that_must_not_come_back_is_removed_later() {
        use crate::queue_resume::tests::HELD;

        let explicit: Act = |side| {
            let profile = side.profile.clone();
            side.launch(profile.as_deref(), true, false, true);
        };
        let ways: [(&str, &[Act]); 6] = [
            ("a start with a file", &[explicit]),
            ("something opens", &[|side| side.cancel()]),
            ("the page plays", &[|side| side.page_plays()]),
            ("History is cleared", &[|side| side.discard_kept()]),
            (
                "something opens after a private session",
                &[PRIVATE, PUBLIC, |side| side.let_go()],
            ),
            (
                "History is cleared in a private session",
                &[PRIVATE, |side| side.discard_held()],
            ),
        ];
        for (what, acts) in ways {
            for quits in [false, true] {
                let dir = closed_in_a_page();
                let (mut side, _) = start(dir.path());
                HELD.set(true);
                for act in acts {
                    act(&mut side);
                }
                HELD.set(false);
                assert!(queue_resume::latest(dir.path()).is_some(), "{what}");
                if quits {
                    // It writes nothing, and nothing takes the place of the document.
                    side.set_private(true);
                    let empty = Playlist::default();
                    let front = FrontQueue {
                        private_session: true,
                        ..idle(&empty)
                    };
                    side.quit(&front, WAIT);
                } else {
                    side.set_private(false);
                    side.cancel(); // the next thing opens, and then the player crashes
                }
                assert_eq!(queue_resume::latest(dir.path()), None, "{what}, {quits}");
            }
        }

        // One that was saved since is another one.
        let dir = closed_in_a_page();
        let (mut side, _) = start(dir.path());
        HELD.set(true);
        side.cancel();
        HELD.set(false);
        let list = pages();
        let (mut other, _) = start(dir.path());
        quit(&mut other, &front_at(&list, 5.0));
        side.cancel();
        assert_eq!(start(dir.path()).1.map(|(_, position)| position), Some(5.0));
    }

    #[test]
    fn a_file_in_the_trash_takes_only_its_rows_from_a_queue_that_nobody_has_seen() {
        // The disk answers afterwards.
        let shelf = shelf();
        let (mut side, answer) = shelf.silent();
        side.file_left(&shelf.films[0]);
        answer.send(Some(shelf.queue.clone())).unwrap();
        let queue = side.take().expect("the other film");
        assert_eq!(queue.entries, shelf.queue.entries[1..]);
        assert!(!shelf.on_disk());

        // Or the player ends before that. After a private session it is no different.
        let trash: [Act; 2] = [|_| {}, PRIVATE];
        for before in trash {
            for (gone, left) in [(0, &["two.mkv"][..]), (1, &[])] {
                shelf.save();
                let (mut side, _answer) = shelf.silent();
                before(&mut side);
                side.file_left(&shelf.films[gone]);
                let empty = Playlist::default();
                side.quit(&idle(&empty), WAIT);
                assert_eq!(shelf.next(), left);

                // The Trash answers once the window has closed.
                shelf.save();
                let (mut side, _answer) = shelf.silent();
                before(&mut side);
                side.quit(&idle(&empty), WAIT);
                side.file_left(&shelf.films[gone]);
                side.saved_without(&shelf.films[gone]).unwrap()();
                assert_eq!(shelf.next(), left);
            }
        }
    }

    /// Nothing of it was written at the quit, as a folder was still being read over it.
    #[test]
    fn a_queue_that_stayed_on_disk_comes_back_without_the_files_that_are_gone() {
        let films = tempfile::tempdir().unwrap();
        let [one, two] = ["one.mkv", "two.mkv"].map(|name| {
            let path = films.path().join(name);
            std::fs::write(&path, b"fixture").unwrap();
            path
        });
        let rows = [
            PlaylistItem::Local(one.clone()),
            url(PAGE),
            PlaylistItem::Local(two.clone()),
            url(NEXT),
        ];
        let list = Playlist::from_items(rows.to_vec(), Some(&url(PAGE)), false);
        let dir = tempfile::tempdir().unwrap();
        let (mut side, _) = start(dir.path());
        let playing = FrontQueue {
            position: Some(77.5),
            ..front(&list, list.current())
        };
        quit(&mut side, &playing);

        let (mut side, shown) = start(dir.path());
        let (list, _) = shown.unwrap();
        let reading = FrontQueue {
            playlist: None,
            ..front(&list, None)
        };
        quit(&mut side, &reading);
        side.kept_rows(&list);
        // The second write may come first.
        let first = side.saved_without(&one).unwrap();
        let second = side.saved_without(&two).unwrap();
        second();
        first();
        let (list, position) = start(dir.path()).1.expect("the rest comes back");
        assert_eq!(list.items(), [url(PAGE), url(NEXT)]);
        assert_eq!(position, 77.5);
    }

    #[test]
    fn a_file_that_is_gone_after_the_quit_takes_only_its_own_rows_along() {
        let films = tempfile::tempdir().unwrap();
        let [one, two, three] = ["one", "two", "three"].map(|name| {
            let path = films.path().join(name).with_extension("mkv");
            std::fs::write(&path, b"fixture").unwrap();
            path
        });
        let item = |path: &PathBuf| PlaylistItem::Local(path.clone());
        let rows = vec![item(&two), item(&one), item(&two), item(&three)];
        for (shuffle, early) in [(false, false), (false, true), (true, false)] {
            let mut list = Playlist::from_items(rows.clone(), Some(&item(&one)), false);
            list.set_shuffle(shuffle);
            for (gone, left) in [(&two, Some(vec![item(&one), item(&three)])), (&one, None)] {
                let dir = tempfile::tempdir().unwrap();
                let mut side = ShellQueueResume::default();
                side.launch(Some(dir.path()), false, false, true);
                side.player_ready();
                let front = FrontQueue {
                    playlist: Some(&list),
                    lane: MediaLane::Video,
                    source: Some(&item(&one)),
                    position: Some(30.0),
                    private_session: false,
                    resume_enabled: true,
                };
                let writer = side.quit(&front, WAIT).unwrap();
                if early {
                    side.saved_without(gone).unwrap()();
                    writer.join().unwrap();
                } else {
                    writer.join().unwrap();
                    side.saved_without(gone).unwrap()();
                }
                assert!(side.saved_without(gone).is_none(), "once is enough");
                let saved = queue_resume::take(dir.path()).unwrap().map(|queue| {
                    let mut restored = Playlist::default();
                    assert!(queue.restore(&mut restored));
                    assert_eq!(restored.current(), Some(&item(&one)));
                    assert_eq!(restored.shuffle(), shuffle);
                    restored.items().to_vec()
                });
                assert_eq!(saved, left, "{shuffle} {early}");
            }
        }
    }

    #[test]
    fn what_leaves_history_after_the_quit_does_not_come_back() {
        let films = tempfile::tempdir().unwrap();
        let film = |name: &str| {
            let path = films.path().join(name);
            std::fs::write(&path, b"fixture").unwrap();
            PlaylistItem::Local(path)
        };
        let (one, two) = (film("one.mkv"), film("two.mkv"));
        let list = Playlist::from_items(vec![one.clone(), two.clone()], Some(&one), false);
        for (gone, comes_back) in [(&one, false), (&two, false), (&film("other.mkv"), true)] {
            // The document is published before the file leaves, or would be after it.
            for early in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let mut side = ShellQueueResume::default();
                side.launch(Some(dir.path()), false, false, true);
                side.player_ready();
                let front = FrontQueue {
                    playlist: Some(&list),
                    lane: MediaLane::Video,
                    source: Some(&one),
                    position: Some(30.0),
                    private_session: false,
                    resume_enabled: true,
                };
                let writer = side.quit(&front, WAIT).unwrap();
                if early {
                    side.forget_saved(gone);
                    writer.join().unwrap();
                } else {
                    writer.join().unwrap();
                    side.forget_saved(gone);
                }
                let saved = queue_resume::take(dir.path()).unwrap();
                assert_eq!(saved.is_some(), comes_back, "{gone:?} {early}");
            }
        }
    }

    #[test]
    fn something_else_a_private_session_and_a_cleared_history_leave_no_page() {
        let dir = closed_in_a_page();
        let (mut side, _) = start(dir.path());
        side.cancel(); // something else was opened
        assert_eq!(queue_resume::latest(dir.path()), None);

        let dir = closed_in_a_page();
        let (mut side, _) = start(dir.path());
        side.discard_kept();
        assert_eq!(queue_resume::latest(dir.path()), None);

        let dir = closed_in_a_page();
        let list = pages();
        let mut side = ShellQueueResume::default();
        side.launch(Some(dir.path()), false, true, true);
        let private = FrontQueue {
            private_session: true,
            position: Some(9.0),
            ..front(&list, list.current())
        };
        quit(&mut side, &private);
        assert_eq!(
            start(dir.path()).1.unwrap().1,
            77.5,
            "neither read nor replaced"
        );
    }

    #[test]
    fn a_page_under_a_song_stays_and_a_live_one_has_no_place() {
        let dir = closed_in_a_page();
        let (mut side, _) = start(dir.path());
        side.set_aside();
        side.cancel(); // the song opens
        assert!(side.waits_for_play(&url(PAGE)));
        assert_eq!(queue_resume::latest(dir.path()), Some(Slot::YouTube));
        side.restoring(url(PAGE), 77.5);
        side.cancel(); // now something replaces it
        assert_eq!(queue_resume::latest(dir.path()), None);

        let list = pages();
        quit(&mut side, &front(&list, list.current()));
        assert_eq!(start(dir.path()).1.unwrap().1, 0.0);
    }

    #[test]
    fn a_page_under_a_song_still_waits_after_the_history_was_cleared() {
        let dir = closed_in_a_page();
        let (mut side, _) = start(dir.path());
        side.discard_kept();
        side.wait(url(PAGE), 0.0);
        side.set_aside();
        side.cancel(); // the song opens
        side.cancel(); // and the next one
        assert!(side.waits_for_play(&url(PAGE)));
        side.restoring(url(PAGE), 0.0);
        side.cancel(); // now something replaces it
        assert!(!side.waits_for_play(&url(PAGE)));
    }

    #[test]
    fn a_page_that_is_looked_up_or_refused_keeps_the_place_it_was_opened_at() {
        for refused in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (mut side, _) = start(dir.path());
            let mut list = pages();
            list.set_current_index(1);
            side.cancel();
            side.opens(url(NEXT), 1200.0);
            let source = list.current().filter(|_| !refused);
            quit(&mut side, &front(&list, source));
            let (list, position) = start(dir.path()).1.unwrap();
            assert_eq!((position, list.current_index()), (1200.0, Some(1)));
        }
    }

    #[test]
    fn a_page_queued_with_a_start_time_keeps_its_queue_and_its_own_place() {
        let dir = tempfile::tempdir().unwrap();
        let (mut side, _) = start(dir.path());
        let row = url(&format!("{PAGE}&t=90s"));
        let list = Playlist::from_items(vec![row.clone(), url(NEXT)], Some(&row), false);
        side.opens(url(PAGE), 90.0);
        assert_eq!(side.place_of(&row), Some(90.0));
        // The engine plays the address without the time.
        let source = url(PAGE);
        let playing = FrontQueue {
            position: Some(300.0),
            ..front(&list, Some(&source))
        };
        quit(&mut side, &playing);
        let (list, position) = start(dir.path()).1.unwrap();
        assert_eq!((position, list.len()), (300.0, 2));
    }

    #[test]
    fn a_place_is_private_until_the_page_plays_on_outside_the_private_session() {
        let row = url(PAGE);
        let mut side = ShellQueueResume::default();
        side.opens(row.clone(), 600.0);
        side.set_private(true);
        side.plays(&row, 600.0); // paused where it was
        assert!(!side.is_private_place(&row));
        side.plays(&row, 2400.0);
        assert!(side.is_private_place(&row));
        side.set_private(false);
        side.plays(&row, 2400.0); // paused still
        side.restoring(row.clone(), 2400.0);
        assert!(side.is_private_place(&row));
        assert!(!side.is_private_place(&url(NEXT)));
        side.plays(&row, 2401.0);
        assert!(!side.is_private_place(&row));

        // Opened in private, it never loaded.
        side.set_private(true);
        side.cancel();
        side.opens(row.clone(), 0.0);
        side.set_private(false);
        assert!(side.is_private_place(&row));
        // The viewer opens it anew.
        side.cancel();
        side.opens(row.clone(), 0.0);
        assert!(!side.is_private_place(&row));
        side.keep_mark(&url(NEXT), true);
        assert!(!side.is_private_place(&row));
        side.keep_mark(&row, true);
        assert!(side.is_private_place(&row));

        // A public place that is shown again in a private session.
        side.set_private(true);
        side.wait(url(NEXT), 77.0);
        side.keep_mark(&url(NEXT), false);
        assert!(!side.is_private_place(&url(NEXT)));
    }

    #[test]
    fn a_private_session_puts_a_waiting_page_away_and_nothing_of_it_costs_the_document() {
        let saved = |dir: &tempfile::TempDir| queue_resume::latest(dir.path());
        for (parked, quits) in [(false, false), (true, false), (false, true), (true, true)] {
            let dir = closed_in_a_page();
            let (mut side, shown) = start(dir.path());
            let (list, _) = shown.unwrap();
            if parked {
                side.set_aside();
                side.cancel();
            }
            side.hold();
            side.set_private(true);
            side.cancel(); // a file opens
            side.discard_kept(); // and leaves History again
            side.set_private(false);
            side.cancel(); // it is closed only now
            assert!(side.is_holding());
            assert_eq!(saved(&dir), Some(Slot::YouTube));
            if quits {
                // While something of the session is still open.
                let front = FrontQueue {
                    playlist: None,
                    ..front(&list, None)
                };
                quit(&mut side, &front);
                side.discard_held(); // something of it leaves History as the player closes
                assert_eq!(saved(&dir), Some(Slot::YouTube));
                continue;
            }

            side.give_back(url(PAGE), 77.5, parked);
            assert!(!side.is_holding() && side.waits_for_play(&url(PAGE)));
            assert_eq!(side.is_parked(&url(PAGE)), parked);
            if parked {
                side.cancel(); // the next song
                assert_eq!(saved(&dir), Some(Slot::YouTube));
                side.restoring(url(PAGE), 77.5);
            }
            assert_eq!(side.place_of(&url(PAGE)), Some(77.5));
            side.cancel(); // now something replaces it
            assert_eq!(saved(&dir), None);
        }
        // What else ends it while it is put away.
        let ends: [fn(&mut ShellQueueResume); 2] =
            [ShellQueueResume::let_go, ShellQueueResume::discard_held];
        for end in ends {
            let dir = closed_in_a_page();
            let (mut side, _) = start(dir.path());
            side.hold();
            end(&mut side);
            assert!(!side.is_holding());
            assert_eq!(saved(&dir), None);
        }
    }

    #[test]
    fn of_two_queues_only_the_last_one_comes_back() {
        let dir = closed_in_a_page();
        // A version that knows only the shared document closed after it.
        let file = dir.path().join("a.mkv");
        std::fs::write(&file, b"media").unwrap();
        let files = Playlist::from_items(vec![PlaylistItem::Local(file)], None, false);
        let mut files = files;
        files.set_current_index(0);
        let page = dir.path().join("queue-resume-youtube.json");
        let earlier = std::time::SystemTime::now() - Duration::from_secs(60);
        let old = std::fs::File::options().write(true).open(&page).unwrap();
        old.set_modified(earlier).unwrap();
        queue_resume::save(dir.path(), &ResumeQueue::capture(&files, 3.0).unwrap()).unwrap();
        let mut side = ShellQueueResume::default();
        side.launch(Some(dir.path()), false, false, true);
        side.player_ready();
        let deadline = Instant::now() + WAIT;
        let queue = loop {
            if let Some(queue) = side.take() {
                break queue;
            }
            assert!(side.is_reading() && Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(queue.position, 3.0);
        assert!(!page.exists());
    }
}

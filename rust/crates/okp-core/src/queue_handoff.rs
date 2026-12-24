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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::jellyfin;
use crate::media_lanes::MediaLane;
use crate::playlist::{Playlist, PlaylistItem};
use crate::queue_resume::{self, JellyfinRef, ResumeQueue, Slot};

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
    pending: Option<Receiver<ResumeQueue>>,
    ready: bool,
    private_session: bool,
    /// For a quit before the restored item has loaded: a Jellyfin title that waits for
    /// its account, or an item that is loading.
    place: Option<Place>,
    /// The Jellyfin document of the last start is on disk.
    kept: bool,
    /// It is, and the queue in it is parked: what opens now does not replace it.
    aside: bool,
    /// The title that did not open before its queue was parked.
    parked: Option<PlaylistItem>,
    /// This process started in a private session, so what is on disk was never shown.
    unseen: bool,
    /// What the client opened of a restored queue. The addresses die with the sign-in and
    /// with the content policy; the references do not.
    opened: HashMap<String, JellyfinRef>,
    /// Films the viewer opened from the library. They play on when a new policy withdraws
    /// what they were opened with.
    films: HashMap<String, JellyfinRef>,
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
        self.unseen = private_session;
        if private_session {
            return;
        }
        if explicit || !resume_enabled {
            self.clear();
            return;
        }
        let Some(profile) = self.profile.clone() else {
            return;
        };
        // Claimed or opened here, so that a slow reader never takes a later quit's queue.
        // Without a saved queue these are two failed lookups and no thread.
        type Read = Box<dyn FnOnce() -> std::io::Result<Option<ResumeQueue>> + Send>;
        let (read, waits): (Read, bool) = match queue_resume::claim(&profile) {
            Ok(Some(claim)) => {
                // This version leaves one document. With both, a version that does not
                // know the other one closed later.
                drop_jellyfin(&profile);
                (Box::new(move || claim.read()), false)
            }
            _ => match queue_resume::waiting(&profile) {
                Ok(Some(stored)) => (Box::new(move || stored.read()), true),
                _ => return,
            },
        };
        let (send, receive) = mpsc::channel();
        let reader = thread::Builder::new()
            .name("queue-resume".into())
            .spawn(move || {
                if let Ok(Some(queue)) = read() {
                    let _ = send.send(queue);
                }
            });
        self.kept = waits;
        self.pending = reader.is_ok().then_some(receive);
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
            self.pending = None;
        }
    }

    /// Something else was opened, closed or asked for: nothing comes back.
    pub fn cancel(&mut self) {
        self.pending = None;
        self.place = None;
        if !self.private_session {
            self.unseen = false;
            self.drop_kept();
        }
    }

    /// Something was chosen that may open nothing in the end. A queue that is still being
    /// read does not come over it now. One that waits for its account stays on disk until
    /// something opens.
    pub fn leave_unread(&mut self) {
        self.pending = None;
    }

    /// History was cleared or something was removed from it. A queue that is
    /// still being read may hold it, so that queue does not come back.
    pub fn discard_unread(&mut self) {
        self.unseen = false;
        if self.pending.take().is_some() {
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
    /// [`ResumeQueue::current_is_jellyfin`], shows it and calls [`Self::wait`].
    pub fn take(&mut self) -> Option<ResumeQueue> {
        if !self.ready {
            return None;
        }
        match self.pending.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => None,
            result => {
                self.pending = None;
                result.ok()
            }
        }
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
        {
            self.kept |= std::mem::take(&mut self.aside);
            self.parked = None;
        }
        self.place = Some(Place { row, position });
    }

    /// The taken queue is on screen, and `row`, its current one, opens nothing until
    /// its account is there. Then it starts `position` seconds in.
    pub fn wait(&mut self, row: PlaylistItem, position: f64) {
        self.restoring(row, position);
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
        self.parked.as_ref() == Some(row)
    }

    /// The engine plays `row` and is `position` seconds in. When its source breaks off
    /// later, Retry and the next start go on from there.
    pub fn plays(&mut self, row: &PlaylistItem, position: f64) {
        if let Some(place) = &mut self.place
            && place.row == *row
        {
            place.position = position;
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
        let place = self.place.as_ref().filter(|place| place.row == *row)?;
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
    /// had: a profile changes with the content policy. The client checks each title again.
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
        rows.retain(|(_, row)| row.profile == profile || earlier.contains(&row.profile));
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
        if std::mem::take(&mut self.kept)
            && let Some(profile) = &self.profile
        {
            drop_jellyfin(profile);
        }
    }

    fn clear(&mut self) {
        self.kept = false;
        self.aside = false;
        let Some(profile) = &self.profile else {
            return;
        };
        if let Err(error) = queue_resume::clear(profile) {
            eprintln!("Could not drop the saved queue: {}", error.kind());
        }
        drop_jellyfin(profile);
    }

    /// The shell closes: keep `front` for the next start, or make sure nothing
    /// comes back. Returns the thread that writes, which publishes nothing once
    /// `grace` has passed.
    pub fn quit(&mut self, front: &FrontQueue<'_>, grace: Duration) -> Option<JoinHandle<()>> {
        let pending = self.pending.take();
        if front.private_session {
            return None;
        }
        let profile = self.profile.clone()?;
        let deadline = Instant::now() + grace;
        let queue = self.capture(front);
        // Closed before the queue of the last start was on screen: keep it.
        let unread = pending.filter(|_| front.source.is_none() && front.resume_enabled);
        if queue.is_none() && unread.is_none() {
            // What waits for its account is on disk already, unless something was opened
            // or forgotten since.
            let on_disk = self.kept || self.aside || self.unseen;
            if !(on_disk && front.resume_enabled) || self.waiting_row_left(front) {
                self.clear();
            }
            return None;
        }
        thread::Builder::new()
            .name("queue-quit".into())
            .spawn(move || {
                let Some(queue) =
                    queue.or_else(|| unread.and_then(|read| read.recv_timeout(grace).ok()))
                else {
                    return;
                };
                if let Err(error) = save(&profile, &queue, deadline) {
                    eprintln!("Could not keep the queue: {}", error.kind());
                }
            })
            .ok()
    }

    /// The title that waited is not the current row any more: the viewer chose another one.
    fn waiting_row_left(&self, front: &FrontQueue<'_>) -> bool {
        self.place
            .as_ref()
            .zip(front.playlist)
            .is_some_and(|(place, list)| list.current() != Some(&place.row))
    }

    fn capture(&self, front: &FrontQueue<'_>) -> Option<ResumeQueue> {
        let list = front.playlist?;
        if !front.resume_enabled {
            return None;
        }
        let current = list.current()?;
        let place = self.place.as_ref().filter(|place| place.row == *current);
        let place = place.map(|place| place.position);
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
            Some(source) if source != current => None,
            Some(_) if !gone => ResumeQueue::capture(&list, front.position.or(place)?),
            Some(_) => ResumeQueue::capture_waiting(&list, front.position.or(place)?),
            None => ResumeQueue::capture_waiting(&list, place?),
        };
        Some(queue?.in_lane(front.lane))
    }
}

fn drop_jellyfin(profile: &Path) {
    if let Err(error) = queue_resume::clear_in(profile, Slot::Jellyfin) {
        eprintln!("Could not drop the saved queue: {}", error.kind());
    }
}

/// One quit leaves one document.
fn save(profile: &Path, queue: &ResumeQueue, deadline: Instant) -> std::io::Result<()> {
    let slot = if queue.current_is_jellyfin() {
        Slot::Jellyfin
    } else {
        Slot::Shared
    };
    let prepared = queue_resume::prepare_in(profile, slot, queue)?;
    if Instant::now() >= deadline {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    prepared.commit()?;
    match slot {
        Slot::Shared => drop_jellyfin(profile),
        Slot::Jellyfin => queue_resume::clear(profile)?,
    }
    Ok(())
}

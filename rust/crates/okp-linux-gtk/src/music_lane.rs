//! The shell side of the two playback lanes (Video and Music, okp-core `media_lanes`).
//!
//! One engine plays one lane. Choosing a song while a film plays parks the film's session
//! playlist, position and pause state; the return pill swaps the lanes back, loading the
//! parked item at its position and parking the other. Opens from elsewhere (Home, History,
//! Open File) start the Video lane and park a playing album the same way.

use super::*;
use okp_core::media_lanes::{LaneChange, MediaLane, ParkedLane};
use okp_core::music_library::MusicAlbum;
use okp_session::history::OpenedAs;

pub(crate) type Lanes = okp_core::media_lanes::MediaLanes<SessionPlaylist>;

/// A session can own both the playing source and a parked album. Retire its
/// handles before a new account can see their titles or try to play them.
pub(crate) fn retire_jellyfin(state: &Rc<RefCell<PlayerState>>) {
    retire(state, false);
}

/// The server ended the sign-in while a song had parked a film. The film stays parked: it can
/// come back once the same account has signed in again.
pub(crate) fn retire_jellyfin_but_parked_film(state: &Rc<RefCell<PlayerState>>) {
    retire(state, true);
}

fn is_library_stream(item: &PlaylistItem) -> bool {
    matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url))
}

/// A row of a queue that came back from the last start and still waits for its account. It
/// opens nothing and names nothing, so it outlives a sign-out.
fn waits_for_account(item: &PlaylistItem) -> bool {
    matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_resume_placeholder(url))
}

fn retire(state: &Rc<RefCell<PlayerState>>, keep_parked_film: bool) {
    let remote = |item: &PlaylistItem| is_library_stream(item) && !waits_for_account(item);
    let playing = current_history_source(&state.borrow()).is_some_and(|item| remote(&item));
    if playing {
        if let Some(mpv) = state.borrow().mpv.as_ref() {
            let _ = mpv.stop();
        }
        crate::playlist_ops::retire_but_the_last_choice(state);
        state.borrow_mut().lanes.set_loaded(false);
    }
    let mut state = state.borrow_mut();
    state.playlist.remove_unavailable_matching(remote);
    if keep_parked_film && parked_library_film(&state).is_some() {
        return;
    }
    drop_parked_rows(&mut state, remote);
}

/// Take the rows that `gone` names out of the parked queue, and the queue with its last one.
pub(crate) fn drop_parked_rows(state: &mut PlayerState, gone: impl Fn(&PlaylistItem) -> bool) {
    drop_rows(state, gone);
    crate::file_choices::drop_files_of_gone_film(state);
}

fn drop_rows(state: &mut PlayerState, gone: impl Fn(&PlaylistItem) -> bool) {
    let resumes = state.settings.resume_enabled() && !state.private_session;
    if let Some(parked) = state.lanes.parked_mut() {
        let before = parked.queue.list().current().cloned();
        let rows = parked.queue.list().items().len();
        parked.queue.withdraw_matching(gone);
        let current = parked.queue.list().current();
        let stays = current.is_some() && current == before.as_ref();
        if stays || parked.queue.list().items().len() == rows {
            return;
        }
        if current.is_some() || parked.queue.select_first_remaining() {
            let row = parked.queue.list().current().expect("selected item");
            let title = match row {
                PlaylistItem::Url(url) => okp_core::jellyfin::direct_play_title(url),
                PlaylistItem::Local(_) => None,
            };
            let title = title.or_else(|| parked.queue.entry_title(row));
            parked.title = display_title(&title.unwrap_or_else(|| row.display_name()));
            // It opens where History has it, as from Up Next. A song has no place there.
            let place = state.history.resume_position_for_source(row);
            parked.position = place.filter(|_| resumes).unwrap_or(0.0);
            // It was never there: History can still take this place back.
            parked.arrived = false;
            parked.private = false;
            // Another row than the one that was set aside. In a private queue it has not been
            // open in public.
            if parked.queue.is_private() {
                state.remote.parked_again(true);
            }
            let source = crate::queue_resume::history_source(row);
            state.parked_row_was_out = state.history.marks(&source).removed;
            state.parked_row_is_new = true;
        } else {
            state.lanes.drop_parked();
        }
    }
}

/// The file `gone` leaves the parked queue, as when it goes to the Trash.
#[cfg(test)]
pub(crate) fn drop_parked_file(state: &mut PlayerState, gone: &PlaylistItem) {
    drop_parked_rows(state, |row| row == gone);
}

/// A content policy has withdrawn the songs of a library album. The return pill does not offer
/// what cannot play.
pub(crate) fn drop_withdrawn_album(state: &mut PlayerState) {
    drop_parked_rows(
        state,
        |item| matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_withdrawn_song(url)),
    );
}

/// The server refused an album or a library, which ended its songs. Up Next and the return pill name
/// none of them any more, and the others keep their order. The song that plays gives way to the next
/// one that is still open. That one waits, paused, when songs do not follow each other by themselves
/// or when it is the first one again.
pub(crate) fn withdraw_songs(state: &Rc<RefCell<PlayerState>>) {
    let gone = |item: &PlaylistItem| matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_withdrawn_song(url));
    let ended = current_history_source(&state.borrow()).is_some_and(|item| gone(&item));
    let follows = state.borrow_mut().playlist.withdraw_matching(gone);
    if ended {
        let (paused, held) = {
            let state = state.borrow();
            let mpv = state.mpv.as_ref();
            let paused = mpv.is_some_and(|mpv| mpv.observed_playback_state().paused);
            // What waited for Play already may wait in the player's own pause.
            let held = state.history.is_held();
            (paused && !held, held)
        };
        let waits = paused || held || follows.as_ref().is_some_and(|next| !next.plays_on);
        if waits {
            set_paused(state, true); // ahead of the load, so that nothing of it is heard
        }
        let row = follows.as_ref().map(|next| next.open.item().clone());
        // Nobody chose the next one, so a film that was asked for still opens.
        if follows.is_some_and(|next| crate::playlist_ops::play_planned(state, next.open)) {
            if waits {
                // History changes once the viewer presses Play.
                let history = &mut state.borrow_mut().history;
                if paused {
                    history.restored_item_loads();
                } else {
                    history.holds_for_play();
                }
            }
        } else {
            if row.is_none_or(|row| !crate::queue_resume::failed_in_front(&state.borrow(), &row)) {
                if let Some(mpv) = state.borrow().mpv.as_ref() {
                    let _ = mpv.stop();
                }
                crate::playlist_ops::retire_all_but_a_read(state);
                state.borrow_mut().lanes.set_loaded(false);
            }
            if waits && !paused {
                set_paused(state, false); // nothing waits, and the viewer has not paused
            }
        }
    }
    drop_parked_rows(&mut state.borrow_mut(), gone);
}

/// Whether songs of the library are set aside, or queued in front, that a new content policy
/// would end.
pub(crate) fn holds_library_songs(state: &PlayerState) -> bool {
    let parked = state.lanes.parked().map(|parked| &parked.queue);
    let queues = parked.into_iter().chain([&state.playlist]);
    queues.flat_map(|queue| queue.list().items()).any(|row| {
        matches!(row, PlaylistItem::Url(url)
            if okp_core::jellyfin::queued_music_track(url).is_some())
    })
}

/// Whether [`append_album`] would add to a queue that is not of a private session.
pub(crate) fn appends_in_public(state: &PlayerState) -> bool {
    if state.lanes.is_loaded() && state.lanes.active() == MediaLane::Music {
        return !state.playlist.is_private();
    }
    let parked = state.lanes.parked();
    parked.is_some_and(|parked| parked.lane == MediaLane::Music && !parked.queue.is_private())
}

/// Append to Music even while the video lane is in front.
pub(crate) fn append_album(
    state: &Rc<RefCell<PlayerState>>,
    items: Vec<PlaylistItem>,
) -> QueueOutcome {
    let mut state = state.borrow_mut();
    let private = state.private_session;
    let queue = if state.lanes.is_loaded() && state.lanes.active() == MediaLane::Music {
        &mut state.playlist
    } else if let Some(parked) = state
        .lanes
        .parked_mut()
        .filter(|p| p.lane == MediaLane::Music)
    {
        &mut parked.queue
    } else {
        return QueueOutcome::NothingLoaded;
    };
    let current = queue.list().current().cloned();
    let outcome = if matches!(items.first(), Some(PlaylistItem::Local(_))) {
        queue.queue(items, QueueInsertMode::Append, current.as_ref())
    } else {
        queue.queue_direct_play_items(items, current.as_ref())
    };
    if private && matches!(outcome, QueueOutcome::Queued(_)) {
        queue.keep_private(); // also when it is set aside: it holds songs of the session now
    }
    outcome
}

pub(crate) fn shuffle_album<T>(items: &mut [T]) {
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    okp_core::playlist::shuffle_items(items, &mut seed);
}

/// Play `album` from track `index`, `start` seconds in, as the Music lane.
pub(crate) fn play_album_track(
    state: &Rc<RefCell<PlayerState>>,
    album: &MusicAlbum,
    index: usize,
    start: f64,
) -> bool {
    let items: Vec<PlaylistItem> = album
        .tracks
        .iter()
        .map(|track| PlaylistItem::Local(track.path.clone()))
        .collect();
    start_lane(state, MediaLane::Music, items, index, start)
}

/// Start `items` from `index` as a fresh queue of `lane`, parking the other lane if it is
/// the one loaded.
pub(crate) fn start_lane(
    state: &Rc<RefCell<PlayerState>>,
    lane: MediaLane,
    items: Vec<PlaylistItem>,
    index: usize,
    start: f64,
) -> bool {
    let Some(current) = items.get(index).cloned() else {
        return false;
    };
    crate::playlist_ops::choose(state); // a folder still read would land in what is set aside
    crate::file_choices::settle_server_film(&mut state.borrow_mut());
    let change = state.borrow().lanes.plan_start(lane);
    let parks_unnamed = state.borrow().remote.parks_unnamed();
    let parked_opened_as = state.borrow().parked_opened_as.clone();
    let parked_row_is_new = state.borrow().parked_row_is_new;
    let parked_choices = std::mem::take(&mut state.borrow_mut().parked_choices);
    let parked_subtitles = state.borrow_mut().parked_subtitles.take();
    let outgoing = match change {
        LaneChange::ParkAndStart => park_loaded(state),
        _ => None,
    };
    let previous = {
        let mut state = state.borrow_mut();
        let list = okp_core::playlist::Playlist::from_items(items, Some(&current), false);
        let mut queue = SessionPlaylist::from(list);
        queue.new_queue_opened(state.private_session || state.opening_from_private);
        if let Some(library) = state.library.upgrade() {
            library.fill_queue(&state, lane, &mut queue);
        }
        std::mem::replace(&mut state.playlist, queue)
    };
    let private = state.borrow().private_session || state.borrow().opening_from_private;
    // Those of the queue it takes the place of: the engine may refuse it.
    let before = std::mem::take(&mut state.borrow_mut().choices);
    let loaded = open_current(state, start, private);
    let mut state_mut = state.borrow_mut();
    if loaded {
        if lane == MediaLane::Video {
            state_mut.server_film.memory.breaks_off(); // a queue of its own
        } else if state_mut.playlist.opened_private() {
            let source = state_mut.source_generation;
            state_mut.remote.keep_unnamed(source);
        }
        if outgoing.is_none() {
            state_mut.parked_choices = parked_choices; // still the same one
            state_mut.parked_subtitles = parked_subtitles;
        }
        video_or_album_starts(&mut state_mut, lane, outgoing);
        drop(state_mut);
        set_paused(state, false);
        log_lane(state, "start");
    } else {
        // Nothing changed hands: put the queue that was loaded back.
        state_mut.remote.parked_again(parks_unnamed);
        state_mut.parked_opened_as = parked_opened_as;
        state_mut.parked_row_is_new = parked_row_is_new;
        let set_aside = std::mem::replace(&mut state_mut.parked_choices, parked_choices);
        let files = std::mem::replace(&mut state_mut.parked_subtitles, parked_subtitles);
        if let Some(files) = files {
            state_mut.server_subtitles = files.loader;
        }
        state_mut.choices = if outgoing.is_some() {
            set_aside
        } else {
            before
        };
        state_mut.playlist = previous;
        if let Some(outgoing) = outgoing {
            state_mut.playlist = outgoing.queue;
            let front = state_mut.playlist.list().current().cloned();
            drop(state_mut);
            if let Some(row) = front.filter(waits_for_account) {
                crate::queue_resume::wait_for_account(state, row, outgoing.position);
            }
        }
    }
    loaded
}

/// What asking for the parked lane did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaneReturn {
    /// Nothing is parked, or it did not open; what was loaded stays loaded.
    Nothing,
    /// A film of the library asks its server for a new address. The loaded lane goes on until
    /// the film opens, and the film stays parked if it does not.
    Opening,
    Swapped,
}

/// Bring the parked lane back where it stopped and park the loaded one.
pub(crate) fn swap_lanes(state: &Rc<RefCell<PlayerState>>) -> LaneReturn {
    let film = parked_library_film(&state.borrow());
    let library = state.borrow().library.upgrade();
    // A film of a restored queue opens again under its own address, or waits as it did.
    let asks = |stream: &String| {
        !okp_core::jellyfin::is_saved_playlist_stream(stream)
            && !okp_core::jellyfin::is_resume_placeholder(stream)
    };
    if let (Some(stream), Some(library)) = (film.filter(asks), &library) {
        library.return_film(&stream);
        return LaneReturn::Opening;
    }
    if state.borrow().lanes.parked().is_some() {
        crate::playlist_ops::choose(state);
    }
    if swap_loaded(state) {
        LaneReturn::Swapped
    } else {
        LaneReturn::Nothing
    }
}

/// The address of the Jellyfin film or episode a song parked. The address opened once, so it
/// cannot be loaded again.
pub(crate) fn parked_library_film(state: &PlayerState) -> Option<String> {
    let parked = state.lanes.parked()?;
    match parked.queue.list().current()? {
        item @ PlaylistItem::Url(url)
            if parked.lane == MediaLane::Video && is_library_stream(item) =>
        {
            Some(url.clone())
        }
        _ => None,
    }
}

/// The return pill does not name the film until it is back.
pub(crate) fn unname_parked_film(state: &mut PlayerState) {
    if parked_library_film(state).is_some()
        && let Some(parked) = state.lanes.parked_mut()
    {
        parked.title = "Jellyfin title".to_owned();
    }
}

/// Bring the parked film back under its `fresh` address, where it stopped.
pub(crate) fn return_parked_film(
    state: &Rc<RefCell<PlayerState>>,
    spent: &str,
    fresh: &str,
) -> bool {
    {
        let mut state = state.borrow_mut();
        let Some(parked) = state.lanes.parked_mut() else {
            return false;
        };
        let mut list = parked.queue.list().clone();
        if !list.replace_item(
            &PlaylistItem::Url(spent.to_owned()),
            PlaylistItem::Url(fresh.to_owned()),
        ) {
            return false;
        }
        let titles: Vec<(String, String)> = parked
            .queue
            .list()
            .items()
            .iter()
            .filter_map(|item| match item {
                PlaylistItem::Url(url) => {
                    let title = parked.queue.entry_title(item)?;
                    let url = if url == spent { fresh } else { url };
                    Some((url.to_owned(), title))
                }
                PlaylistItem::Local(_) => None,
            })
            .collect();
        let kept_out = parked.queue.is_kept_from_next_start();
        let private = parked.queue.is_private();
        parked.queue = SessionPlaylist::from(list);
        if kept_out {
            parked.queue.keep_from_next_start();
        }
        if private {
            parked.queue.keep_private();
        }
        for (url, title) in titles {
            parked.queue.set_url_title(url, title);
        }
    }
    swap_loaded(state)
}

fn swap_loaded(state: &Rc<RefCell<PlayerState>>) -> bool {
    if state.borrow().lanes.parked().is_none() {
        return false;
    }
    crate::file_choices::settle_server_film(&mut state.borrow_mut());
    // What a private session is the first to bring in front is of that session, also after it. The
    // rest of a queue that it has only passed is not.
    let row_is_new = std::mem::take(&mut state.borrow_mut().parked_row_is_new);
    let first_shown = row_is_new && state.borrow().private_session;
    let unnamed = first_shown || state.borrow().remote.parks_unnamed();
    let opened_as = state.borrow_mut().parked_opened_as.take();
    let was_held = opened_as.as_ref().is_some_and(OpenedAs::was_held);
    let choices = std::mem::take(&mut state.borrow_mut().parked_choices);
    let subtitles = state.borrow_mut().parked_subtitles.take();
    let outgoing = park_loaded(state);
    let Some(incoming) = state.borrow_mut().lanes.swap(outgoing) else {
        return false;
    };
    let (lane, position, paused) = (incoming.lane, incoming.position, incoming.paused);
    let (arrived, private) = (incoming.arrived, incoming.private);
    let title = incoming.title;
    let kept_out = crate::queue_resume::kept_out_row(&state.borrow(), &incoming.queue);
    // It may be asked for by something that is itself opened from a private session.
    let asked = {
        let mut state = state.borrow_mut();
        let asked = state.opening_from_private;
        // The film itself, and not what follows in its queue.
        let private_queue = incoming.queue.is_private() || state.private_session;
        state.opening_from_private |= unnamed || kept_out.is_some() && private_queue;
        state.playlist = incoming.queue;
        asked
    };
    let before = state.borrow().source_generation;
    let (of_queue, give_back) = choices.split(!row_is_new);
    state.borrow_mut().choices = of_queue;
    let opened = open_current(state, position, private);
    state.borrow_mut().opening_from_private = asked;
    // The row that was set aside is gone since. Nobody has chosen the one in its place, which comes
    // back paused, and that pause is the viewer's or the player's as before.
    let new_row_waits = |state: &mut PlayerState| {
        if opened && row_is_new && was_held {
            state.history.holds_for_play();
        } else if opened && row_is_new && paused {
            state.history.restored_item_loads();
        }
    };
    // History was cleared after the row had come there. It has never played, so that is no reason to
    // leave it out once it does.
    if !state.borrow().parked_row_was_out {
        new_row_waits(&mut state.borrow_mut());
    }
    if let Some((row, mut marks)) = kept_out {
        if row_is_new && !was_held && !paused && !state.borrow().parked_row_was_out {
            marks.removed = false; // the album goes on at once, and this is its first time
        }
        state.borrow_mut().history.restore_marks(&row, marks);
    }
    if opened {
        {
            let mut state = state.borrow_mut();
            if !row_is_new {
                give_back(&mut state);
                if let Some(mut files) = subtitles {
                    files.loader.loads_again();
                    state.server_subtitles = files.loader;
                }
            }
            if state.private_session {
                state.playlist.keep_private(); // the session shows it from now on
            }
            if let Some(mut opened) = opened_as {
                if state.playlist.is_private() {
                    opened.in_private_queue();
                }
                state.history.returned_as(&opened);
            }
            new_row_waits(&mut state);
            // The film is unnamed, but the viewer's own queue stays theirs.
            if unnamed && state.playlist.is_private() {
                crate::playlist_ops::chosen_in_private(&mut state);
            } else {
                let source = state.source_generation;
                state.remote.same_media(unnamed, source);
            }
        }
        drop_withdrawn_album(&mut state.borrow_mut());
        // The row did not open, and the pause that the player had set for it ends with it.
        let failed = was_held && !state.borrow().history.is_held();
        // It was a card before as well, so its pause is nobody's. One that has played has the viewer's.
        let card = !arrived && crate::queue_resume::title_waits(&state.borrow());
        set_paused(state, paused && !failed && !card);
        log_lane(state, "swap");
        return true;
    }
    // Nothing changed hands: what was loaded is loaded, and the other lane is parked again.
    let mut state = state.borrow_mut();
    state.parked_opened_as = opened_as;
    state.parked_row_is_new = row_is_new;
    give_back(&mut state);
    let state = &mut *state;
    std::mem::swap(&mut state.choices, &mut state.parked_choices);
    let files = std::mem::replace(&mut state.parked_subtitles, subtitles);
    if let Some(files) = files {
        state.server_subtitles = files.loader;
    }
    state.remote.parked_again(unnamed);
    if state.source_generation != before {
        // Its failure card is in front, and names it.
        let source = state.source_generation;
        state.remote.same_media(unnamed, source);
    }
    let refused = ParkedLane {
        lane,
        queue: std::mem::take(&mut state.playlist),
        position,
        arrived,
        private,
        paused,
        title,
    };
    if state.lanes.parked().is_some() {
        if let Some(loaded) = state.lanes.swap(Some(refused)) {
            state.playlist = loaded.queue;
        }
    } else {
        state.lanes.started(lane.other(), Some(refused));
        state.lanes.set_loaded(false);
    }
    false
}

/// Play/Pause on a Music bar: toggles the loaded album, or brings a parked album back.
pub(crate) fn toggle_music(state: &Rc<RefCell<PlayerState>>) {
    let (music_loaded, music_parked) = {
        let state = state.borrow();
        (
            state.lanes.is_loaded() && state.lanes.active() == MediaLane::Music,
            state.lanes.parked_lane() == Some(MediaLane::Music),
        )
    };
    if music_loaded {
        crate::playback::toggle_play_pause(state);
    } else if music_parked {
        swap_lanes(state);
    }
}

/// Previous/Next on a Music bar: a step within the loaded album, or a parked album comes back. A
/// step that does not open is no reason to pause.
pub(crate) fn step_music(state: &Rc<RefCell<PlayerState>>, direction: isize) {
    if music_is_loaded(state) {
        crate::playlist_ops::navigate_playlist(state, direction);
    } else {
        toggle_music(state);
    }
}

/// A click on a row of the Music queue, as [`step_music`].
pub(crate) fn jump_music(state: &Rc<RefCell<PlayerState>>, index: usize) {
    if music_is_loaded(state) {
        crate::playlist_ops::jump_playlist_index(state, index);
    } else {
        toggle_music(state);
    }
}

pub(crate) fn music_is_loaded(state: &Rc<RefCell<PlayerState>>) -> bool {
    let state = state.borrow();
    state.lanes.is_loaded()
        && state.lanes.active() == MediaLane::Music
        && crate::playback::has_loaded_media_state(&state)
}

/// A History, Home or Open File open is about to replace what plays. When it replaces an
/// album with something outside the album's queue, the album is parked first so the return
/// pill can bring it back, also when the queue holds the same address. Steps within the loaded
/// queue (Next, EOF advance, Retry, the first video of a playlist page) are not lane changes, and
/// they say so: see `queue_step`.
pub(crate) fn note_external_open(state: &mut PlayerState) {
    if state.lane_opening {
        return;
    }
    if state.lanes.active() != MediaLane::Music {
        return;
    }
    let loaded = state.lanes.is_loaded();
    if loaded && state.queue_step {
        return;
    }
    let outgoing = if loaded { snapshot_loaded(state) } else { None };
    video_or_album_starts(state, MediaLane::Video, outgoing);
}

/// `song` starts from Music, over the film in front.
#[cfg(test)]
pub(crate) fn park_for(state: &mut PlayerState, song: &PlaylistItem) {
    let outgoing = snapshot_loaded(state);
    state.playlist = SessionPlaylist::from(okp_core::playlist::Playlist::from_items(
        vec![song.clone()],
        Some(song),
        false,
    ));
    video_or_album_starts(state, MediaLane::Music, outgoing);
}

/// A fresh queue of `lane` is in front. What was parked may go for it.
fn video_or_album_starts(
    state: &mut PlayerState,
    lane: MediaLane,
    outgoing: Option<ParkedLane<SessionPlaylist>>,
) {
    if outgoing.is_some() || state.lanes.parked_lane() == Some(lane) {
        crate::queue_resume::parked_queue_goes(state);
    }
    state.lanes.started(lane, outgoing);
    drop_withdrawn_album(state);
}

/// The lanes follow the engine: a closed source leaves nothing loaded.
pub(crate) fn sync_loaded(state: &Rc<RefCell<PlayerState>>, has_media: bool) {
    let mut state = state.borrow_mut();
    if state.lanes.is_loaded() != has_media && !state.lane_opening {
        state.lanes.set_loaded(has_media);
    }
}

/// The parked lane's display: title and position, for the return pill.
pub(crate) fn parked_summary(state: &PlayerState) -> Option<(MediaLane, String, f64)> {
    state
        .lanes
        .parked()
        .map(|parked| (parked.lane, parked.title.clone(), parked.position))
}

fn music_queue_items(state: &PlayerState) -> Vec<PlaylistItem> {
    if state.lanes.is_loaded() && state.lanes.active() == MediaLane::Music {
        return state.playlist.list().items().to_vec();
    }
    state
        .lanes
        .parked()
        .filter(|parked| parked.lane == MediaLane::Music)
        .map(|parked| parked.queue.list().items().to_vec())
        .unwrap_or_default()
}

/// The Music queue, loaded or parked, with the index of its current item.
pub(crate) fn music_queue(state: &PlayerState) -> (Vec<PlaylistItem>, Option<usize>) {
    let items = music_queue_items(state);
    let current = if state.lanes.is_loaded() && state.lanes.active() == MediaLane::Music {
        state.playlist.list().current_index()
    } else {
        state
            .lanes
            .parked()
            .filter(|parked| parked.lane == MediaLane::Music)
            .and_then(|parked| parked.queue.list().current_index())
    };
    (items, current)
}

/// Open the current row `start` seconds in. `private`: that place is from a private session.
fn open_current(state: &Rc<RefCell<PlayerState>>, start: f64, private: bool) -> bool {
    let current = state.borrow().playlist.list().current().cloned();
    if let Some(row) = current.filter(waits_for_account) {
        if let Some(mpv) = state.borrow().mpv.as_ref() {
            let _ = mpv.stop();
        }
        crate::playlist_ops::retire_loaded_media(state);
        crate::queue_resume::wait_for_account(state, row, start);
        return true;
    }
    let page = state.borrow().playlist.list().current().cloned();
    if let Some(row) = page.filter(|row| state.borrow().queue_resume.waits_for_play(row)) {
        if let Some(mpv) = state.borrow().mpv.as_ref() {
            let _ = mpv.stop();
        }
        crate::playlist_ops::retire_loaded_media(state);
        crate::queue_resume::wait_for_play(state, row.clone(), start);
        state.borrow_mut().queue_resume.keep_mark(&row, private);
        crate::queue_resume::ask_library(state);
        return true;
    }
    let open = {
        let mut state = state.borrow_mut();
        let Some(index) = state.playlist.list().current_index() else {
            return false;
        };
        // The lane's own position wins over what History remembers for the item.
        state.next_launch_directives = None;
        state.lane_start = Some(start.max(0.0));
        state.lane_opening = true;
        state.playlist.jump(index)
    };
    // A video that is refused at once is in front all the same, with its card and its queue.
    let loaded = open.is_some_and(|open| {
        let row = open.item().clone();
        crate::playlist_ops::play_planned(state, open)
            || crate::queue_resume::video_failed(&state.borrow(), &row)
    });
    if loaded && start <= 0.0 {
        crate::playlist_ops::item_begins(state); // nothing cleared is left in it
        if state.borrow().opening_from_private {
            crate::playlist_ops::keep_private_place(state);
        }
    }
    let mut state = state.borrow_mut();
    state.lane_opening = false;
    state.lane_start = None;
    let video = current_history_source(&state).filter(crate::queue_resume::is_video);
    if loaded {
        // The page is looked up first, so the engine is told the place once it plays.
        state.pending_resume = video
            .as_ref()
            .filter(|_| start > 0.0)
            .map(|_| PendingResume {
                source_generation: state.source_generation,
                target: launch_args::ResumeTarget {
                    seconds: start,
                    origin: launch_args::ResumeOrigin::ExplicitLaunch,
                },
            });
    }
    // A title of the last start keeps its place also when it does not open now.
    if crate::queue_resume::has_opened(&state)
        && let Some(row) = current_history_source(&state)
    {
        state.queue_resume.restoring(row, start.max(0.0));
    } else if let Some(row) = video.filter(|_| loaded) {
        state.queue_resume.opens(row.clone(), start.max(0.0));
        state.queue_resume.keep_mark(&row, private);
    }
    loaded
}

fn park_loaded(state: &Rc<RefCell<PlayerState>>) -> Option<ParkedLane<SessionPlaylist>> {
    snapshot_loaded(&mut state.borrow_mut())
}

fn snapshot_loaded(state: &mut PlayerState) -> Option<ParkedLane<SessionPlaylist>> {
    if !crate::playback::has_loaded_media_state(state) {
        return None;
    }
    let playback = state.mpv.as_ref().map(Mpv::observed_playback_state);
    // A video that has not come to its place yet, or failed, has one. The engine does not know it.
    let not_there = state.media_load_state != network_media::MediaLoadState::Playing
        || state.pending_resume.is_some();
    let looked_up =
        current_history_source(state).filter(|row| not_there && crate::queue_resume::is_video(row));
    // A film that did not open yet has a place, and the engine has nothing of it.
    let waits = current_history_source(state).filter(|_| crate::queue_resume::title_waits(state));
    let set_aside = waits.is_some();
    let paused = match waits.as_ref() {
        Some(row) if waits_for_account(row) || state.queue_resume.waits_for_play(row) => true,
        Some(_) if state.history.awaiting_play() => {
            !crate::queue_resume::restored_wants_play(state)
        }
        _ => playback.is_some_and(|playback| playback.paused),
    };
    let position = match waits.or(looked_up) {
        Some(row) => state.queue_resume.place_of(&row),
        None if crate::queue_resume::plays_live_page(state) => None, // it means nothing later
        None => state
            .mpv
            .as_ref()
            .and_then(crate::queue_resume::place_to_keep),
    }
    .filter(|position| position.is_finite())
    .unwrap_or(0.0)
    .max(0.0);
    let private =
        current_history_source(state).is_some_and(|row| state.queue_resume.is_private_place(&row));
    if set_aside {
        state.queue_resume.set_aside();
    }
    let title = display_title(&crate::nfo_title::current_media_title(state));
    let lane = state.lanes.active();
    state.remote.source_parked(state.source_generation);
    crate::playlist_ops::look_at_waiting_choices(state);
    state.parked_opened_as = state.history.opened_as();
    state.parked_row_is_new = false;
    crate::file_choices::park_choices(state);
    crate::file_choices::park_server_subtitles(state);
    // An open that was still being read gives way to what is chosen now. A queue that waits for it
    // would not come back at the next start. The folder of the film itself is read to its end.
    if state.playlist.is_opening() {
        state.playlist.stop_reading();
    }
    let queue = std::mem::take(&mut state.playlist);
    Some(ParkedLane {
        lane,
        queue,
        position,
        arrived: !not_there,
        private,
        paused,
        title,
    })
}

/// `Interstellar.mp4` → `Interstellar`: the pill names the film, not its file.
pub(crate) fn display_title(title: &str) -> String {
    let trimmed = title.trim();
    let path = Path::new(trimmed);
    if okp_core::media_formats::is_media(path)
        && let Some(stem) = path.file_stem()
    {
        return stem.to_string_lossy().into_owned();
    }
    trimmed.to_owned()
}

fn set_paused(state: &Rc<RefCell<PlayerState>>, paused: bool) {
    if let Some(mpv) = state.borrow().mpv.as_ref()
        && let Err(error) = mpv.set_paused(paused)
    {
        eprintln!("Failed to restore pause state after a lane change: {error}");
    }
}

fn log_lane(state: &Rc<RefCell<PlayerState>>, action: &str) {
    if env::var_os("OKP_DEBUG_MEDIA_LANES").is_none() {
        return;
    }
    let state = state.borrow();
    let current = state
        .playlist
        .list()
        .current()
        .map(PlaylistItem::display_name)
        .unwrap_or_default();
    let parked = state
        .lanes
        .parked()
        .map(|parked| {
            format!(
                "{} '{}' at {:.3}s paused={} queue={}",
                parked.lane.label(),
                parked.title,
                parked.position,
                parked.paused,
                parked.queue.list().len()
            )
        })
        .unwrap_or_else(|| "none".to_owned());
    eprintln!(
        "media-lanes {action}: active={} current='{current}' queue={} parked={parked}",
        state.lanes.active().label(),
        state.playlist.list().len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_album(tracks: &[&str]) -> (tempfile::TempDir, PlayerState, Vec<PlaylistItem>) {
        let dir = tempfile::tempdir().expect("album folder");
        let items: Vec<PlaylistItem> = tracks
            .iter()
            .map(|name| {
                let path = dir.path().join(name);
                std::fs::write(&path, []).expect("track");
                PlaylistItem::Local(path)
            })
            .collect();
        let list = Playlist::from_items(items.clone(), items.get(1), false);
        let mut state = PlayerState {
            history: history::HistoryStore::open_test(dir.path().join("history.json")),
            playlist: SessionPlaylist::from(list),
            ..PlayerState::default()
        };
        let PlaylistItem::Local(current) = &items[1] else {
            unreachable!()
        };
        state.current_file = Some(current.clone());
        state.lanes.started(MediaLane::Music, None);
        (dir, state, items)
    }

    #[test]
    fn local_album_appends_to_music_while_a_video_is_in_front() {
        let (dir, mut state, items) = state_with_album(&["A.wav", "B.wav"]);
        note_external_open(&mut state);
        let state = Rc::new(RefCell::new(state));
        let extra = PlaylistItem::Local(dir.path().join("C.wav"));
        assert!(matches!(
            append_album(&state, vec![extra.clone()]),
            QueueOutcome::Queued(1)
        ));
        let (songs, index) = music_queue(&state.borrow());
        assert_eq!(index, Some(1));
        assert_eq!(&songs[..2], &items);
        assert_eq!(songs[2], extra);
        assert_eq!(state.borrow().lanes.active(), MediaLane::Video);
    }

    #[test]
    fn an_album_that_waited_through_a_private_session_does_not_come_back() {
        let (_dir, mut state, _items) = state_with_album(&["A.wav", "B.wav"]);
        note_external_open(&mut state);
        let comes_back = |state: &PlayerState| {
            let parked = state.lanes.parked().expect("the album is parked");
            parked.queue.for_next_start().is_some()
        };
        assert!(comes_back(&state));

        crate::playback::set_private_session(&mut state, true);
        assert!(!comes_back(&state));
        crate::playback::set_private_session(&mut state, false);
        assert!(!comes_back(&state));
    }

    #[test]
    fn sign_out_keeps_local_tail_of_a_parked_remote_album() {
        let (_dir, mut state, items) = state_with_album(&["A.wav", "B.wav"]);
        let remote = PlaylistItem::Url("okpjellyfin://example/Music.audio".into());
        let mut mixed = vec![remote.clone()];
        mixed.extend(items.clone());
        state.lanes.started(
            MediaLane::Video,
            Some(ParkedLane {
                lane: MediaLane::Music,
                queue: SessionPlaylist::from(Playlist::from_items(mixed, Some(&remote), false)),
                position: 50.0,
                arrived: true,
                private: false,
                paused: false,
                title: "Remote".into(),
            }),
        );
        let state = Rc::new(RefCell::new(state));
        retire_jellyfin(&state);
        let state = state.borrow();
        let parked = state.lanes.parked().expect("local songs still parked");
        assert_eq!(parked.queue.list().items(), items);
        assert_eq!(parked.queue.list().current(), Some(&items[0]));
        assert_eq!(parked.position, 0.0);
        assert_eq!(parked.title, "A");
    }

    #[test]
    fn sign_out_forgets_parked_streams_and_keeps_local_playback() {
        let (_dir, mut state, items) = state_with_album(&["A.wav", "B.wav"]);
        let remote = PlaylistItem::Url("okpjellyfin://example/Music.audio".into());
        let parked = ParkedLane {
            lane: MediaLane::Music,
            queue: SessionPlaylist::from(Playlist::from_items(
                vec![remote.clone()],
                Some(&remote),
                false,
            )),
            position: 0.0,
            arrived: true,
            private: false,
            paused: true,
            title: "Album".into(),
        };
        state.lanes.started(MediaLane::Video, Some(parked));
        state
            .playlist
            .queue_direct_play_items(vec![remote], Some(&items[1]));
        assert_eq!(state.playlist.list().len(), 3);
        let state = Rc::new(RefCell::new(state));
        retire_jellyfin(&state);
        let state = state.borrow();
        assert!(state.lanes.parked().is_none());
        assert_eq!(state.playlist.list().items(), items);
        assert_eq!(state.playlist.list().current(), Some(&items[1]));
        assert!(state.lanes.is_loaded());
    }

    #[test]
    fn opening_a_film_from_history_parks_the_playing_album_with_its_queue() {
        let (_dir, mut state, items) =
            state_with_album(&["01 - Crystal Ann.wav", "02 - Alison Hell.wav"]);
        note_external_open(&mut state);
        assert_eq!(state.lanes.active(), MediaLane::Video);
        let parked = state.lanes.parked().expect("album parked");
        assert_eq!(parked.lane, MediaLane::Music);
        assert_eq!(parked.queue.list().items(), items.as_slice());
        assert_eq!(parked.queue.list().current_index(), Some(1));
        assert_eq!(parked.title, "02 - Alison Hell");
        // The loaded queue now belongs to the film's open.
        assert!(state.playlist.list().is_empty());
        let (queue, current) = music_queue(&state);
        assert_eq!((queue.len(), current), (2, Some(1)));
    }

    #[test]
    fn opening_a_youtube_video_after_stopped_music_switches_lane_to_video() {
        let (_dir, mut state, _items) =
            state_with_album(&["01 - Crystal Ann.wav", "02 - Alison Hell.wav"]);
        state.lanes.set_loaded(false);
        note_external_open(&mut state);
        assert_eq!(state.lanes.active(), MediaLane::Video);
        assert!(state.lanes.parked().is_none());
    }

    #[test]
    fn next_track_within_the_album_is_not_a_lane_change() {
        let (_dir, mut state, items) =
            state_with_album(&["01 - A.wav", "02 - B.wav", "03 - C.wav"]);
        state.queue_step = true;
        note_external_open(&mut state);
        assert_eq!(state.lanes.active(), MediaLane::Music);
        assert!(state.lanes.parked().is_none());
        assert_eq!(state.playlist.list().items(), items);
    }

    #[test]
    fn a_lane_change_in_progress_is_not_an_outside_open() {
        let (_dir, mut state, _items) = state_with_album(&["01 - A.wav", "02 - B.wav"]);
        state.lane_opening = true;
        note_external_open(&mut state);
        assert_eq!(state.lanes.active(), MediaLane::Music);
        assert!(state.lanes.parked().is_none());
    }

    #[test]
    fn pill_titles_drop_media_extensions() {
        assert_eq!(display_title("Interstellar.mp4"), "Interstellar");
        assert_eq!(display_title("  The Last Beacon  "), "The Last Beacon");
        assert_eq!(display_title("notes.txt"), "notes.txt");
    }
}

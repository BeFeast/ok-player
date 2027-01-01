//! Up Next across a restart of the player (#993, #1313).
//!
//! What is kept, what is dropped and the file are `okp_core::queue_handoff`'s and
//! `okp_core::queue_resume`'s. This module loads the queue that came back, paused, and says what
//! is in front when the window closes. Of the two lanes only the one in front is kept.
//!
//! A queue that stopped in a Jellyfin title is shown at once, with a card that says what it
//! waits for. The library page asks the server when it is signed in (`resumed_queue`). One that
//! stopped in a YouTube video waits for Play (#1313): a start asks YouTube for nothing.

use super::*;
use okp_core::history::HistoryMarks;
use okp_core::media_lanes::MediaLane;
use okp_core::play_on::{self, PlayOn};
use okp_core::queue_handoff::same_row;
use okp_session::queue_handoff::{FrontQueue, JellyfinRows};
use std::time::SystemTime;

/// The process started; `explicit` when its command line named a launch target.
pub(crate) fn begin_queue_resume(state: &Rc<RefCell<PlayerState>>, explicit: bool) {
    let mut state = state.borrow_mut();
    let state = &mut *state;
    state.queue_resume.launch(
        state.settings.path().parent(),
        explicit,
        state.private_session,
        state.settings.resume_enabled(),
    );
}

pub(crate) struct PlayOnLaunch {
    permission: PlayOn,
    choice: Choice,
    restoring: Option<(PlaylistItem, f64, u64)>,
}

pub(crate) fn begin_play_on(state: &mut PlayerState, explicit: bool, pressed: Option<&str>) {
    let marked = state
        .settings
        .path()
        .parent()
        .is_some_and(play_on::take_mark);
    state.play_on = pressed
        .filter(|_| {
            marked && !explicit && !state.private_session && state.settings.resume_enabled()
        })
        .and_then(PlayOn::read)
        .filter(|permission| permission.in_time(SystemTime::now()))
        .map(|permission| PlayOnLaunch {
            permission,
            choice: state.last_choice.last(),
            restoring: None,
        });
}

fn play_on_when_loaded(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    let Some(launch) = &state.play_on else {
        return;
    };
    let now = SystemTime::now();
    if state.private_session
        || !state.settings.resume_enabled()
        || !state.last_choice.is_last(launch.choice)
        || !launch.permission.in_time(now)
    {
        state.play_on = None;
        return;
    }
    let Some((row, place, generation)) = &launch.restoring else {
        return;
    };
    if *generation != state.source_generation
        || state.media_load_state == network_media::MediaLoadState::Failed
    {
        state.play_on = None;
        return;
    }
    if state.media_load_state != network_media::MediaLoadState::Playing {
        return;
    }
    let open = current_history_source(&state);
    let Some(mpv) = &state.mpv else {
        return;
    };
    let playback = mpv.observed_playback_state();
    // FileLoaded can precede the report of the duration and the initial seek.
    if playback.paused
        && launch.permission.goes_on(
            now,
            (row, *place),
            open.as_ref(),
            playback.time_pos.unwrap_or(f64::NAN),
            playback.duration,
        )
        && mpv.set_paused(false).is_ok()
    {
        state.play_on = None;
        state.history.release_hold();
    }
}

fn load_for_startup(state: &Rc<RefCell<PlayerState>>, row: &PlaylistItem, position: f64) -> bool {
    let loaded = load_restored(state, row, position, false);
    let mut state = state.borrow_mut();
    let generation = state.source_generation;
    if loaded {
        if let Some(launch) = &mut state.play_on {
            launch.restoring = Some((row.clone(), position, generation));
        }
    } else {
        state.play_on = None;
    }
    loaded
}

/// Why the title in front does not open yet, for the viewer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Waits {
    Connecting,
    SignIn,
    OtherAccount,
    /// What the client said, which names no address and no account.
    Refused(String),
    Gone,
    Ready,
}

impl Waits {
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Connecting => "Connecting to Jellyfin\u{2026}".to_owned(),
            Self::SignIn => {
                "Sign in to Jellyfin in the Library to go on where you stopped.".to_owned()
            }
            Self::OtherAccount => "This title was played with another Jellyfin account or other \
                 library settings. Switch back to go on where you stopped."
                .to_owned(),
            Self::Refused(reason) => format!("{reason} Your place is kept. Retry later."),
            Self::Gone => "Jellyfin does not offer this title now. Your place is kept.".to_owned(),
            Self::Ready => "Jellyfin is connected. Retry to open this title.".to_owned(),
        }
    }
}

/// A row the viewer asked for before its account was there.
#[derive(Clone, Debug)]
pub(crate) struct Chosen {
    row: PlaylistItem,
    /// Whatever the viewer chooses later wins.
    choice: Choice,
}

impl Chosen {
    pub(crate) fn row(&self) -> &PlaylistItem {
        &self.row
    }

    pub(crate) fn is_last(&self, state: &PlayerState) -> bool {
        state.last_choice.is_last(self.choice)
    }
}

/// The restored item moves on, so Retry after a broken source does not go back to its start.
fn follow_place(state: &mut PlayerState) {
    // Until the seek to its place is asked for, the engine is at the start.
    if state.media_load_state != network_media::MediaLoadState::Playing
        || state.pending_resume.is_some()
    {
        return;
    }
    let Some(row) = current_history_source(state) else {
        return;
    };
    if plays_live_page(state) {
        return; // its place means nothing later
    }
    // The next look takes back the target of a seek that its server does not answer.
    let position = state.mpv.as_ref().and_then(place_to_keep);
    if let Some(position) = position
        && state
            .mpv
            .as_ref()
            .is_some_and(|mpv| !mpv.observed_playback_state().paused)
    {
        state.queue_resume.local_played(&row, position);
    }
    let Some(position) = position.filter(|at| *at > 0.0) else {
        return;
    };
    if state.queue_resume.place_of(&row).is_some() {
        moves_to(state, &row, position);
    } else if has_opened(state) {
        // A later title of the queue.
        state.queue_resume.restoring(row, position);
    } else if is_video(&row) {
        state.queue_resume.opens(row, position);
    }
}

/// `row`, whose place the queue keeps, is `position` seconds in.
fn moves_to(state: &mut PlayerState, row: &PlaylistItem, position: f64) {
    // Paused after a private session, it does not play on.
    let paused = |mpv: &Mpv| mpv.observed_playback_state().paused;
    if !state.private_session
        && state.queue_resume.is_private_place(row)
        && state.mpv.as_ref().is_some_and(paused)
    {
        return;
    }
    state.queue_resume.plays(row, position);
    note_public_place(state, row, position);
}

/// The connection of the open title broke, and it was last played at `position`: Retry goes on
/// there, also when that was after the last look of [`follow_place`].
pub(crate) fn broke_off_at(state: &mut PlayerState, position: f64) {
    if position > 0.0
        && state.pending_resume.is_none()
        && let Some(row) = current_history_source(state)
        && state.queue_resume.place_of(&row).is_some()
    {
        moves_to(state, &row, position);
    }
}

/// The video whose queue was put away for a private session plays on after it: the queue comes
/// back there, or at the start of a video that was watched to its end.
fn note_public_place(state: &mut PlayerState, row: &PlaylistItem, position: f64) {
    if state.private_session || state.queue_resume.is_private_place(row) {
        return;
    }
    let length = |mpv: &Mpv| mpv.observed_playback_state().duration;
    let ended = state
        .mpv
        .as_ref()
        .and_then(length)
        .is_some_and(|length| length > 0.0 && position >= length - 1.0);
    if let Some(away) = &mut state.put_away
        && away.row().is_some_and(|away| same_row(away, row))
    {
        away.aside.position = if ended { 0.0 } else { position };
    }
}

/// [`poll_queue_resume`] in the window. A disk that wakes up slowly answers late: the page that
/// the viewer has gone to stays, and the bar shows what waits behind it.
pub(crate) fn poll_queue_resume_beside(state: &Rc<RefCell<PlayerState>>, surface: &EmptySurface) {
    let reading = state.borrow().queue_resume.is_reading();
    poll_queue_resume(state);
    let shown = reading && !state.borrow().queue_resume.is_reading();
    let state = state.borrow();
    if shown && crate::playback::has_loaded_media_state(&state) && surface.is_in_use() {
        surface.browsing_overlay.set(true);
        // Now, and not with the end of this poll: the controls of the player would be over the page
        // until the next one.
        surface.set_has_media(true);
        if state.lanes.active() == okp_core::media_lanes::MediaLane::Music {
            surface.music_owns.set(true); // an album goes to its page only when it is chosen
        }
    }
}

/// Show the queue of the last start once it has been read, unless something else was opened
/// meanwhile. Returns whether its current item is loading.
pub(crate) fn poll_queue_resume(state: &Rc<RefCell<PlayerState>>) -> bool {
    play_on_when_loaded(state);
    follow_place(&mut state.borrow_mut());
    note_page_plays(&mut state.borrow_mut());
    let back = settle_put_away(&mut state.borrow_mut());
    if back {
        let library = state.borrow().library.upgrade();
        if let Some(library) = library {
            library.queue_waits();
        }
    }
    let queue = {
        let mut state = state.borrow_mut();
        // What the viewer has chosen is still looked for or read: a film on a silent disk may be gone,
        // and a folder may hold nothing that plays. Then the queue comes back after all, so it is not
        // taken yet.
        if state.mpv.is_none() || state.playlist.is_opening() {
            return false;
        }
        let Some(queue) = state.queue_resume.take() else {
            return false;
        };
        if state.private_session
            || !state.settings.resume_enabled()
            || has_loaded_media_state(&state)
            || state.playlist.is_reading()
        {
            return false;
        }
        queue
    };
    reopen_queue(state, queue)
}

fn reopen_queue(
    state: &Rc<RefCell<PlayerState>>,
    queue: okp_core::queue_resume::ResumeQueue,
) -> bool {
    let jellyfin_rows = queue.unavailable_jellyfin_rows();
    let position = queue.position;
    if queue.current_is_jellyfin() {
        if let Some(row) = show_queue(state, queue, jellyfin_rows) {
            wait_for_account(state, row, position);
        }
        return false;
    }
    if queue.current_is_youtube() {
        if let Some(row) = show_queue(state, queue, jellyfin_rows) {
            wait_for_play(state, row.clone(), position);
            play_on_from_page(state, row, position);
        }
        ask_library(state);
        return false;
    }
    let Some(current) = queue.current_source(&jellyfin_rows) else {
        return false;
    };
    if !load_for_startup(state, &current, position) {
        return false;
    }
    show_queue(state, queue, jellyfin_rows);
    ask_library(state);
    true
}

/// Like the shared session's page restore, this spends the press before asking for
/// the address, using the duration from History. The lookup may finish later.
fn play_on_from_page(state: &Rc<RefCell<PlayerState>>, row: PlaylistItem, place: f64) {
    let should_play = {
        let mut state = state.borrow_mut();
        let Some(launch) = state.play_on.take() else {
            return;
        };
        !state.private_session
            && state.last_choice.is_last(launch.choice)
            && launch.permission.goes_on(
                SystemTime::now(),
                (&row, place),
                Some(&row),
                place,
                state.history.duration_of(&row),
            )
    };
    if should_play && open_page_in_front(state, Some(place), false) {
        let mut state = state.borrow_mut();
        state.play_on_page = Some(state.source_generation);
    }
}

pub(crate) fn can_pause_play_on_page(state: &PlayerState) -> bool {
    state.play_on_page == Some(state.source_generation) && page_opening(state)
}

pub(crate) fn pause_play_on_page(state: &Rc<RefCell<PlayerState>>) -> bool {
    let waiting = {
        let state = state.borrow();
        if !can_pause_play_on_page(&state) {
            return false;
        }
        current_history_source(&state)
            .and_then(|row| state.queue_resume.place_of(&row).map(|place| (row, place)))
    };
    let Some((row, place)) = waiting else {
        return false;
    };
    if let Some(mpv) = &state.borrow().mpv {
        let _ = mpv.stop();
    }
    crate::playlist_ops::retire_loaded_media(state);
    let mut state = state.borrow_mut();
    state.play_on_page = None;
    show_waiting_page(&mut state, row, place);
    true
}

/// Jellyfin titles further on in the queue may open by now.
pub(crate) fn ask_library(state: &Rc<RefCell<PlayerState>>) {
    let library = state.borrow().library.upgrade();
    if let Some(library) = library {
        library.resume_queue(None);
    }
}

/// `row`, a YouTube page, is in front and opens when the viewer presses Play.
pub(crate) fn wait_for_play(state: &Rc<RefCell<PlayerState>>, row: PlaylistItem, position: f64) {
    show_waiting_page(&mut state.borrow_mut(), row, position);
}

fn show_waiting_page(state: &mut PlayerState, row: PlaylistItem, position: f64) {
    let PlaylistItem::Url(url) = &row else {
        return;
    };
    let view = state.playlist.queue_view(None);
    let title = view
        .current_index
        .and_then(|index| view.rows.get(index))
        .map(|row| row.title.clone());
    // The player knows more of one that has just played.
    let known = (state.current_url.as_ref() == Some(url))
        .then(|| state.resolved_url_title.clone())
        .flatten();
    let title = known.or(title).unwrap_or_else(|| "Your video".to_owned());
    let message = if position >= 1.0 {
        format!(
            "{title}\nPlay goes on at {}.",
            okp_core::time_code::format_clock(position)
        )
    } else {
        title
    };
    state.current_file = None;
    state.current_url = Some(url.clone());
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(network_media::LoadFailureSource::url(url.clone()));
    state.last_load_diagnostic = Some(okp_core::playback_failure::PlaybackFailureDiagnostic {
        title: PAGE_WAITS.to_owned(),
        message: message.clone(),
        ..okp_core::playback_failure::PlaybackFailureDiagnostic::application(message)
    });
    state.queue_resume.wait(row, position);
}

const PAGE_WAITS: &str = "You stopped in a YouTube video";

/// The page in front came back from the last start and has not played, also when it failed.
pub(crate) fn page_in_front(state: &PlayerState) -> bool {
    state.media_load_state == network_media::MediaLoadState::Failed
        && current_history_source(state).is_some_and(|row| state.queue_resume.waits_for_play(&row))
}

/// It came back and has not played, whether it waits, opens or failed.
fn page_pending(state: &PlayerState) -> bool {
    state.media_load_state != network_media::MediaLoadState::Playing
        && current_history_source(state).is_some_and(|row| state.queue_resume.waits_for_play(&row))
}

/// Play was pressed, and YouTube has not answered yet.
pub(crate) fn page_opening(state: &PlayerState) -> bool {
    state.media_load_state == network_media::MediaLoadState::Loading && page_pending(state)
}

/// It has not been tried yet: the card offers Play and tells of no failure.
pub(crate) fn page_waits(state: &PlayerState) -> bool {
    page_in_front(state)
        && state
            .last_load_diagnostic
            .as_ref()
            .is_some_and(|card| card.title == PAGE_WAITS)
}

/// Play, Retry or its row: open the page in front at its place, with its queue. Returns false
/// when none waits there.
pub(crate) fn play_page(state: &Rc<RefCell<PlayerState>>, from: Option<f64>) -> bool {
    open_page_in_front(state, from, true)
}

fn open_page_in_front(state: &Rc<RefCell<PlayerState>>, from: Option<f64>, chosen: bool) -> bool {
    let (row, place) = {
        let state = state.borrow();
        let row = current_history_source(&state).filter(|_| page_in_front(&state));
        let Some(row) = row.and_then(|row| current_row(&state, &row)) else {
            return false;
        };
        let place = if chosen && !state.private_session && state.queue_resume.is_private_place(&row)
        {
            Some(place_in_history(&state, &row))
        } else {
            state.queue_resume.place_of(&row)
        };
        (row, from.or(place).unwrap_or(0.0))
    };
    if chosen {
        // First: a folder that is still being read keeps the mark of the queue as it is.
        crate::playlist_ops::choose(state);
        chosen_anew(&mut state.borrow_mut());
    }
    open_page(state, row, place, chosen);
    true
}

/// The current row of the queue, when it is `source`.
pub(crate) fn current_row(state: &PlayerState, source: &PlaylistItem) -> Option<PlaylistItem> {
    let row = state.playlist.list().current()?;
    same_row(row, source).then(|| row.clone())
}

/// Open the page `row`, the current one of the queue, and play it from `place`. `chosen`: the
/// viewer asked for it. Otherwise its saved copy failed, and it goes on from the network.
fn open_page(state: &Rc<RefCell<PlayerState>>, row: PlaylistItem, place: f64, chosen: bool) {
    if chosen {
        crate::playlist_ops::choose(state);
    }
    {
        let mut state = state.borrow_mut();
        state.next_launch_directives = Some(LaunchDirectives {
            resume_seconds: Some(place),
            ..LaunchDirectives::default()
        });
        state.lane_opening = true;
        state.queue_resume.page_opens(true);
        // Play of the one that waits. Any other opens as media does: see `play_chosen_media`.
        let waits = state.queue_resume.waits_for_play(&row);
        let mpv = state.mpv.as_ref().filter(|_| waits);
        if let Some(Err(error)) = mpv.map(|mpv| mpv.set_paused(false)) {
            eprintln!("Could not end the pause: {error}");
        }
    }
    // As from Continue Watching: a saved copy plays without the network.
    let copy = match &row {
        PlaylistItem::Url(url) if chosen => {
            let page = okp_core::url_start::split_start_time(url);
            crate::playlist_ops::load_saved_copy(state, &page, true)
        }
        _ => false,
    };
    let private = {
        let state = state.borrow();
        // A public video that the viewer tries again is public, whatever follows it.
        state.private_session
            || state.opening_from_private
            || state.remote.is_unnamed(state.source_generation)
            || !chosen && names_nothing(&state)
    };
    let loads = copy
        || crate::playlist_ops::in_queue(state, || {
            load_chosen_item(state, row.clone(), open_intent(chosen), private)
        });
    // It is saved while it plays, as any page the viewer opens.
    if loads
        && !copy
        && let PlaylistItem::Url(url) = &row
    {
        arm_replay_cache_candidate(state, okp_core::url_start::url_identity(url));
    }
    let waited = state.borrow().queue_resume.waits_for_play(&row);
    if loads && !waited {
        play_chosen_media(state);
    }
    let mut state = state.borrow_mut();
    state.next_launch_directives = None;
    state.lane_opening = false;
    state.queue_resume.page_opens(false);
    // Also when it fails now or later: Retry opens it there.
    state.queue_resume.restoring(row, place);
    if place <= 0.0 {
        state.pending_resume = None; // it begins there, and a live broadcast stays live
    }
    drop(state);
    if !loads {
        eprintln!("The video of the last start did not open");
    }
}

/// The viewer opened `url` from History, Home or a link. When it is the page that waits, in
/// front or under a song, its queue comes back with it.
pub(crate) fn plays_waiting_page(
    state: &Rc<RefCell<PlayerState>>,
    url: &str,
    from: Option<f64>,
) -> bool {
    let is_asked = |row: PlaylistItem| {
        let alone = okp_core::playlist::Playlist::from_items(vec![row], None, false);
        let asked = PlaylistItem::Url(url.to_owned());
        okp_core::queue_resume::contains_source(&alone, &asked)
    };
    let (in_front, parked) = {
        let state = state.borrow();
        let front = current_history_source(&state).filter(|_| page_pending(&state));
        let parked = state.lanes.parked();
        let parked = parked.and_then(|parked| parked.queue.list().current().cloned());
        let parked = parked.filter(|row| state.queue_resume.waits_for_play(row));
        (front.is_some_and(is_asked), parked.is_some_and(is_asked))
    };
    let back = !in_front && !parked && brings_put_away(state, is_asked);
    if !in_front && !parked && !back {
        return false;
    }
    crate::playlist_ops::choose(state);
    // The second a link names comes with the launch.
    let named = {
        let state = state.borrow();
        let directives = state.next_launch_directives.as_ref();
        directives.and_then(|directives| directives.resume_seconds)
    };
    let from = named.or(from);
    if parked && !in_front {
        let returned = crate::music_lane::swap_lanes(state);
        if !matches!(returned, crate::music_lane::LaneReturn::Swapped) {
            return false;
        }
    }
    if page_opening(&state.borrow()) {
        if let Some(from) = from {
            seek_current_media_to(state, from);
        }
        let mut player = state.borrow_mut();
        if let Some(row) = current_history_source(&player)
            && let Some(from) = from
        {
            player.queue_resume.opens(row, from);
        }
        // What the launch asked for is for this video, not for the next one.
        let directives = player.next_launch_directives.take().unwrap_or_default();
        if directives.has_tracks() {
            player.pending_launch_tracks = Some(PendingLaunchTracks {
                source_generation: player.source_generation,
                subtitle: directives.subtitle,
                audio: directives.audio,
            });
        }
        drop(player);
        play_chosen_media(state);
    } else if !play_page(state, from) {
        return false;
    }
    bring_player_forward_at_next_poll(state);
    true
}

/// After a private session the viewer opens the very title whose queue was put away for it, while
/// something of the session is still open: that closes, and the queue is in front.
fn brings_put_away(
    state: &Rc<RefCell<PlayerState>>,
    is_asked: impl Fn(PlaylistItem) -> bool,
) -> bool {
    let asked = {
        let state = state.borrow();
        let row = state.put_away.as_ref().and_then(PutAway::row).cloned();
        // A late request of the session opens it for itself, and leaves the viewer's queue alone.
        !state.private_session && !state.opening_from_private && row.is_some_and(is_asked)
    };
    if !asked {
        return false;
    }
    crate::playlist_ops::save_current_progress(state);
    if let Some(mpv) = state.borrow().mpv.as_ref() {
        let _ = mpv.stop();
    }
    // What the launch asked for is for this video.
    let directives = state.borrow_mut().next_launch_directives.take();
    crate::playlist_ops::retire_loaded_media(state);
    let mut state = state.borrow_mut();
    state.next_launch_directives = directives;
    let away = state.put_away.take();
    away.is_some_and(|away| show_in_front(&mut state, away))
}

/// Once the page plays, its queue is one like any other.
fn note_page_plays(state: &mut PlayerState) {
    let plays = state.media_load_state == network_media::MediaLoadState::Playing
        && current_history_source(state).is_some_and(|row| state.queue_resume.waits_for_play(&row));
    if plays {
        state.queue_resume.page_plays();
    }
}

/// Whether the card in front tells that the video `row` did not open.
pub(crate) fn video_failed(state: &PlayerState, row: &PlaylistItem) -> bool {
    is_video(row) && failed_in_front(state, row)
}

/// Whether the card in front tells that `row` did not open.
pub(crate) fn failed_in_front(state: &PlayerState, row: &PlaylistItem) -> bool {
    state.media_load_state == network_media::MediaLoadState::Failed
        && current_history_source(state).is_some_and(|front| same_row(&front, row))
}

/// The video in front has not loaded, and its place left History: it starts at its beginning.
fn forget_place_to_open_at(state: &mut PlayerState) {
    if state.media_load_state == network_media::MediaLoadState::Playing {
        return;
    }
    if let Some(row) = current_history_source(state).filter(is_video)
        && !page_pending(state)
    {
        state.queue_resume.opens(row, 0.0);
        state.pending_resume = None;
    }
}

fn is_page(url: &str) -> bool {
    okp_core::youtube_open::is_youtube_url(url)
}

/// One YouTube video. A page of a playlist gives way to the videos on it.
pub(crate) fn is_video(row: &PlaylistItem) -> bool {
    matches!(row, PlaylistItem::Url(url) if is_page(url) && okp_core::url_resolver::youtube_playlist::PlaylistPage::parse(url).is_none())
}

/// A live broadcast of YouTube plays: the engine knows no length.
pub(crate) fn plays_live_page(state: &PlayerState) -> bool {
    let length = |mpv: &Mpv| mpv.observed_playback_state().duration;
    state.media_load_state == network_media::MediaLoadState::Playing
        && state.current_url.as_deref().is_some_and(is_page)
        && state
            .mpv
            .as_ref()
            .is_some_and(|mpv| length(mpv).is_none_or(|length| length <= 0.0))
}

/// Fill Up Next. Returns the current row.
fn show_queue(
    state: &Rc<RefCell<PlayerState>>,
    queue: okp_core::queue_resume::ResumeQueue,
    jellyfin_rows: Vec<String>,
) -> Option<PlaylistItem> {
    let lane = queue.lane();
    let mut state = state.borrow_mut();
    let state = &mut *state;
    state
        .history
        .restored(&mut state.playlist, queue, jellyfin_rows);
    state.lanes.started(lane, None);
    state.playlist.list().current().cloned()
}

/// Load `current` paused at `position`, to wait for Play. It waits for nothing when it has `played`.
fn load_restored(
    state: &Rc<RefCell<PlayerState>>,
    current: &PlaylistItem,
    position: f64,
    played: bool,
) -> bool {
    // The viewer may have paused what was there before, or have every file open paused.
    let viewer_paused = {
        let state = state.borrow();
        let mpv = state.mpv.as_ref();
        mpv.is_some_and(|mpv| mpv.observed_playback_state().paused) && !state.history.is_held()
    };
    // libmpv takes commands in order: the pause is in place before the file is.
    let paused = state
        .borrow()
        .mpv
        .as_ref()
        .is_some_and(|mpv| mpv.set_paused(true).is_ok());
    if !paused {
        return false;
    }
    {
        let mut state = state.borrow_mut();
        state.next_launch_directives = Some(LaunchDirectives {
            resume_seconds: Some(position),
            ..LaunchDirectives::default()
        });
        state.lane_start = Some(position);
        state.lane_opening = true;
    }
    let unnamed = {
        let state = state.borrow();
        state.remote.is_unnamed(state.source_generation)
    };
    let loaded =
        crate::playlist_ops::in_queue(state, || load_playlist_item(state, current.clone(), false));
    let shared = state;
    let mut state = state.borrow_mut();
    state.next_launch_directives = None;
    state.lane_start = None;
    state.lane_opening = false;
    // The load itself starts at the position.
    state.pending_resume = None;
    if played {
        // Tried again as often as it takes, it goes on from there.
    } else if loaded && viewer_paused {
        state.history.restored_item_loads();
    } else if loaded {
        state.history.holds_for_play();
    }
    // Also after a refusal: its place is not lost, and Retry opens it there.
    state.queue_resume.restoring(current.clone(), position);
    // The player opens it again, and it is as private as it was.
    let source = state.source_generation;
    state.remote.same_media(unnamed, source);
    drop(state);
    if loaded && position <= 0.0 {
        crate::playlist_ops::item_begins(shared); // nothing cleared is left in it
        if unnamed {
            keep_private_place(shared);
        }
    }
    loaded
}

/// `row`, the current one, came back from the last start and its account is not there: the
/// player shows it and says so. It opens `position` seconds in once the account is.
pub(crate) fn wait_for_account(state: &Rc<RefCell<PlayerState>>, row: PlaylistItem, position: f64) {
    let library = {
        let mut state = state.borrow_mut();
        show_waiting_film(&mut state, row, position);
        state.library.upgrade()
    };
    say(state, &Waits::SignIn);
    if let Some(library) = library {
        library.queue_waits();
    }
}

fn show_waiting_film(state: &mut PlayerState, row: PlaylistItem, position: f64) {
    let PlaylistItem::Url(url) = &row else {
        return;
    };
    state.current_file = None;
    state.current_url = Some(url.clone());
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(network_media::LoadFailureSource::url(url.clone()));
    state.queue_resume.wait(row, position);
}

/// The addresses of restored Jellyfin rows are gone or, with `all`, go now: the rows wait for
/// the account again, and the one in front keeps its place.
pub(crate) fn wait_again(state: &Rc<RefCell<PlayerState>>, all: bool) {
    follow_place(&mut state.borrow_mut());
    let (front, position) = {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let current = current_history_source(state);
        let position = current
            .as_ref()
            .and_then(|row| state.queue_resume.place_of(row));
        let mut front = None;
        for (row, waits) in state.queue_resume.wait_again(state.playlist.list(), all) {
            if current.as_ref() == Some(&row) {
                front = Some(waits.clone());
            }
            state.playlist.authorized_row(&row, waits);
        }
        if let Some(parked) = state.lanes.parked_mut() {
            for (row, waits) in state.queue_resume.wait_again(parked.queue.list(), all) {
                if parked.queue.list().current() == Some(&row) {
                    // Whoever signs in next is not to read whose film it was.
                    parked.title = "Jellyfin title".to_owned();
                }
                parked.queue.authorized_row(&row, waits);
            }
        }
        (front, position.unwrap_or(0.0))
    };
    let Some(front) = front else {
        return;
    };
    let unnamed = {
        let state = state.borrow();
        state.remote.is_unnamed(state.source_generation)
    };
    crate::playlist_ops::retire_but_the_last_choice(state);
    {
        // The phone hears of the card too, before anything loads.
        let mut state = state.borrow_mut();
        let source = state.source_generation;
        state.remote.same_media(unnamed, source);
    }
    wait_for_account(state, front, position);
}

/// Whether a Jellyfin title of the last start is in front and did not open, with its place kept.
pub(crate) fn title_waits(state: &PlayerState) -> bool {
    let Some(url) = &state.current_url else {
        return false;
    };
    if page_pending(state) {
        return true;
    }
    state.media_load_state == network_media::MediaLoadState::Failed
        && okp_core::jellyfin::is_direct_play(url)
        && state
            .queue_resume
            .place_of(&PlaylistItem::Url(url.clone()))
            .is_some()
}

/// Whether the queue under a song stopped in a title that has not opened yet.
fn parked_title_waits(state: &PlayerState) -> bool {
    let Some(row @ PlaylistItem::Url(url)) = state
        .lanes
        .parked()
        .and_then(|parked| parked.queue.list().current())
    else {
        return false;
    };
    okp_core::jellyfin::is_resume_placeholder(url) || state.queue_resume.is_parked(row)
}

/// The parked queue is about to be replaced. One that only waited is on disk still, and must
/// not come back over what the viewer has chosen since.
pub(crate) fn parked_queue_goes(state: &mut PlayerState) {
    if !parked_title_waits(state) {
        return;
    }
    let Some(parked) = state.lanes.parked() else {
        return;
    };
    let position = parked.position;
    let Some(row) = parked.queue.list().current().cloned() else {
        return;
    };
    state.queue_resume.restoring(row, position);
    state.queue_resume.leaves();
}

/// Whether the title in front is one that came back and plays or can play now. Asking the
/// client for other rows would end it.
pub(crate) fn has_opened(state: &PlayerState) -> bool {
    state
        .current_url
        .as_deref()
        .is_some_and(okp_core::jellyfin::is_saved_playlist_stream)
}

/// Freeze the public queue without touching the engine.
pub(crate) fn hold_for_private(state: &mut PlayerState) {
    if state.put_away.is_some()
        || state.playlist.is_private()
        || state.remote.is_unnamed(state.source_generation)
        || !matches!(
            state.media_load_state,
            network_media::MediaLoadState::Playing | network_media::MediaLoadState::Loading
        )
    {
        return;
    }
    let source = current_history_source(state);
    let position = state
        .pending_resume
        .map(|pending| pending.target.seconds)
        .or_else(|| {
            state
                .mpv
                .as_ref()
                .filter(|_| state.media_load_state == network_media::MediaLoadState::Playing)
                .and_then(place_to_keep)
        });
    state.queue_resume.hold_local(&FrontQueue {
        playlist: state.playlist.for_next_start(),
        lane: state.lanes.active(),
        source: source.as_ref(),
        position,
        private_session: state.private_session,
        resume_enabled: state.settings.resume_enabled(),
    });
}

/// Retire a replacement under its original history policy.
pub(crate) fn prepare_private_return(shared: &Rc<RefCell<PlayerState>>) {
    {
        let mut state = shared.borrow_mut();
        // With keep-open, mpv can reach EOF without emitting EndFile or retiring the source.
        if state.queue_resume.has_public_local()
            && state.lanes.active() == MediaLane::Video
            && state
                .current_url
                .as_deref()
                .is_some_and(okp_core::jellyfin::is_direct_play)
            && state
                .mpv
                .as_ref()
                .is_some_and(|mpv| mpv.observed_end().is_some())
        {
            state.queue_resume.leaves();
        }
    }
    if shared.borrow().queue_resume.returns_local() {
        crate::playlist_ops::choose(shared);
        save_current_progress(shared);
        if let Some(mpv) = shared.borrow().mpv.as_ref() {
            let _ = mpv.stop();
        }
        crate::playlist_ops::clear_loaded_media_state(shared);
        let mut state = shared.borrow_mut();
        state.queue_resume.leaves();
        state.playlist.forget_waiting();
    }
    let mut state = shared.borrow_mut();
    // A public album can acquire private rows without changing who started it.
    if state
        .lanes
        .parked()
        .is_some_and(|parked| parked.lane == MediaLane::Music && parked.queue.opened_private())
    {
        crate::music_lane::drop_parked_rows(&mut state, |_| true);
    }
}

pub(crate) fn reopen_after_private(shared: &Rc<RefCell<PlayerState>>) {
    let jellyfin = shared.borrow_mut().queue_resume.take_public_jellyfin();
    if let Some(queue) = jellyfin {
        shared.borrow_mut().remote.nothing_private_is_open();
        reopen_queue(shared, queue);
        return;
    }
    let Some(queue) = shared.borrow_mut().queue_resume.take_public_local() else {
        return;
    };
    shared.borrow_mut().remote.nothing_private_is_open();
    if queue.reopen {
        if let Some(current) = queue.playlist.current()
            && !load_restored(shared, current, queue.position, false)
        {
            return;
        }
        shared.borrow_mut().lanes.started(MediaLane::Video, None);
    } else {
        let mut state = shared.borrow_mut();
        let playhead = state.mpv.as_ref().and_then(place_to_keep);
        state.queue_resume.local_playhead_at_return(playhead);
    }
    shared
        .borrow_mut()
        .playlist
        .restore_public_local(queue.playlist);
    ask_library(shared);
}

/// The private session was switched. What only waits is put away whole while it lasts: see
/// `okp_core::queue_handoff`.
pub(crate) fn private_session_switched(state: &mut PlayerState, private: bool) {
    if private {
        state.queue_resume.hold();
        // One is still away while something of the session before is open.
        if state.put_away.is_none() {
            state.put_away = waiting_lane(state);
        }
    } else {
        settle_put_away(state);
    }
}

/// What was chosen in a private session opens only now, after it. What waits is put away for it,
/// as the session itself does.
pub(crate) fn opens_late_from_private(state: &mut PlayerState) {
    let waits = title_waits(state);
    private_session_switched(state, true);
    if waits {
        state.playlist.keep_private(); // it is no open of the viewer's when nothing opens
    }
}

/// The queue that is put away comes back, once nothing of the private session is open or being
/// read, or goes, once something else was opened after it. Returns whether another queue than
/// before is shown.
fn settle_put_away(state: &mut PlayerState) -> bool {
    let away = state.put_away.is_some();
    if state.private_session
        || state.playlist.is_opening()
        || !(away || state.queue_resume.is_holding())
    {
        return false;
    }
    // An open that was refused at once has left no queue, and replaces none.
    if has_loaded_media_state(state)
        && !state.playlist.list().is_empty()
        && !state.playlist.is_kept_from_next_start()
    {
        // A song replaces no film: it plays over the queue, as it would without the session.
        let active = state.lanes.active();
        if let Some(PutAway {
            aside: away,
            unnamed,
        }) = state.put_away.take_if(|away| away.lane != active)
            && let Some(row) = away.queue.list().current().cloned()
        {
            state.queue_resume.give_back(row, away.position, true);
            state.lanes.park(away);
            state.parked_opened_as = None; // it was that of what is replaced
            state.parked_row_is_new = false;
            state.parked_choices = Default::default();
            state.parked_subtitles = None;
            state.remote.parked_again(unnamed);
            return true;
        }
        state.put_away = None;
        state.queue_resume.let_go();
        return false;
    }
    let Some(before) = &state.put_away else {
        return false;
    };
    let front = title_waits(state);
    let now = waiting_lane(state);
    let looked_up = page_opening(state);
    // Play of the session goes on, and is still private.
    let played = looked_up && state.remote.is_unnamed(state.source_generation);
    let same = !played && now.as_ref().is_some_and(|now| is_as_it_was(now, before));
    let under_a_song = !front
        && now.is_some_and(|now| match (now.queue.list().current(), before.row()) {
            (Some(now), Some(before)) => same_title(now, before),
            _ => false,
        });
    if !same && !under_a_song && has_loaded_media_state(state) && (!front || looked_up) {
        return false; // something of the session is open
    }
    if !same && !under_a_song {
        let away = state.put_away.take();
        return away.is_some_and(|away| show_in_front(state, away));
    }
    let PutAway {
        aside: before,
        unnamed,
    } = state.put_away.take().expect("a queue that is put away");
    let position = before.position;
    let Some(row) = before.queue.list().current().cloned() else {
        return false;
    };
    if same {
        // Nothing of it was played or changed. It may be on its way to the engine. It is as private
        // as it was: an earlier session may have marked it.
        let forgotten = before.queue.is_kept_from_next_start();
        if let Some(queue) = waiting_playlist(state) {
            // An open that was read in the session and came to nothing has left its mark.
            queue.take_open_across_private();
            queue.new_queue_opened(false);
            if forgotten {
                queue.keep_from_next_start();
            }
            if before.queue.is_private() {
                queue.keep_private();
            }
        }
        if front {
            title_is_unnamed(state, unnamed); // a Play in the session came to nothing
        } else {
            state.remote.parked_again(unnamed); // and the song was played over it
        }
        // The row as it is on screen: a Jellyfin title has another address in the copy.
        let shown = waiting_playlist(state).and_then(|queue| queue.list().current().cloned());
        let shown = shown.unwrap_or(row);
        state
            .queue_resume
            .give_back(shown.clone(), position, !front);
        state.queue_resume.keep_mark(&shown, before.private);
        return false;
    }
    state.queue_resume.give_back(row, position, true);
    if let Some(parked) = state.lanes.parked_mut() {
        *parked = before;
        state.parked_row_is_new = false;
        state.remote.parked_again(unnamed);
    }
    true
}

/// The title that waits in front is named to nobody when it was not before.
fn title_is_unnamed(state: &mut PlayerState, unnamed: bool) {
    if unnamed {
        state.remote.keep_unnamed(state.source_generation);
    } else {
        state.remote.nothing_private_is_open();
    }
}

/// The queue that was put away waits in front again, where nothing is open.
fn show_in_front(state: &mut PlayerState, away: PutAway) -> bool {
    let Some(row) = away.row().cloned() else {
        return false;
    };
    let PutAway {
        aside: before,
        unnamed,
    } = away;
    let position = before.position;
    state.playlist.stop_reading();
    state.playlist = before.queue;
    state.lanes.started(before.lane, None);
    title_is_unnamed(state, unnamed);
    state.queue_resume.give_back(row.clone(), position, false);
    state.queue_resume.keep_mark(&row, before.private);
    if is_video(&row) {
        show_waiting_page(state, row, position);
    } else {
        show_waiting_film(state, row, position);
        put_on_card(state, &Waits::SignIn);
    }
    true
}

/// A queue as it waited, in front or under a song.
#[derive(Debug)]
pub(crate) struct PutAway {
    aside: okp_core::media_lanes::ParkedLane<SessionPlaylist>,
    /// Its title is of an earlier private session: a paired phone and the desktop do not hear of it.
    unnamed: bool,
}

impl std::ops::Deref for PutAway {
    type Target = okp_core::media_lanes::ParkedLane<SessionPlaylist>;

    fn deref(&self) -> &Self::Target {
        &self.aside
    }
}

impl PutAway {
    fn row(&self) -> Option<&PlaylistItem> {
        self.aside.queue.list().current()
    }

    fn begins_at_its_start(&mut self) {
        self.aside.position = 0.0;
    }
}

/// A copy of the queue whose title has not opened: the one in front, or the one under a song.
fn waiting_lane(state: &PlayerState) -> Option<PutAway> {
    let copy = |queue: &SessionPlaylist, position: f64, private, lane, paused, title| {
        okp_core::media_lanes::ParkedLane {
            lane,
            queue: copy_of(queue, &state.queue_resume),
            position,
            arrived: false,
            private,
            paused,
            title,
        }
    };
    if title_waits(state) {
        let row = current_history_source(state)?;
        let position = state.queue_resume.place_of(&row).unwrap_or(0.0);
        let title = crate::music_lane::display_title(&crate::nfo_title::current_media_title(state));
        let active = state.lanes.active();
        let private = state.queue_resume.is_private_place(&row);
        return Some(PutAway {
            aside: copy(&state.playlist, position, private, active, true, title),
            unnamed: state.remote.is_unnamed(state.source_generation),
        });
    }
    let parked = state.lanes.parked().filter(|_| parked_title_waits(state))?;
    let (position, title) = (parked.position, parked.title.clone());
    Some(PutAway {
        aside: copy(
            &parked.queue,
            position,
            parked.private,
            parked.lane,
            parked.paused,
            title,
        ),
        unnamed: state.remote.parks_unnamed(),
    })
}

/// `queue` with the rows of an account as they wait for it: their addresses die in between.
fn copy_of(
    queue: &SessionPlaylist,
    resume: &okp_session::queue_handoff::ShellQueueResume,
) -> SessionPlaylist {
    let mut list = queue.list().clone();
    let waits = resume.wait_again(&list, true);
    for (row, again) in &waits {
        list.replace_item(row, again.clone());
    }
    let mut copy = SessionPlaylist::from(list);
    for row in queue.list().items() {
        if let PlaylistItem::Url(url) = row
            && !waits.iter().any(|(gone, _)| gone == row)
            && let Some(title) = queue.entry_title(row)
        {
            copy.set_url_title(url.clone(), title);
        }
    }
    if queue.is_kept_from_next_start() {
        copy.keep_from_next_start();
    }
    if queue.is_private() {
        copy.keep_private();
    }
    copy
}

fn is_as_it_was(now: &PutAway, before: &PutAway) -> bool {
    let (list, was) = (now.queue.list(), before.queue.list());
    now.position == before.position
        && list.len() == was.len()
        && list
            .items()
            .iter()
            .zip(was.items())
            .all(|(row, was)| same_title(row, was))
        && list.current_index() == was.current_index()
}

/// One row, also when it is a Jellyfin title that got another address in between.
pub(crate) fn same_title(one: &PlaylistItem, other: &PlaylistItem) -> bool {
    let title = |row: &PlaylistItem| match row {
        PlaylistItem::Url(url) => okp_core::jellyfin::resume_pin(url),
        PlaylistItem::Local(_) => None,
    };
    match (title(one), title(other)) {
        (Some((_, one, edition)), Some((_, other, was))) => one == other && edition == was,
        _ => one == other,
    }
}

/// The queue whose title has not opened: the one in front, or the one a song has parked.
fn waiting_playlist(state: &mut PlayerState) -> Option<&mut SessionPlaylist> {
    // The server may have answered that it does not offer the title now.
    if title_waits(state) {
        Some(&mut state.playlist)
    } else if parked_title_waits(state) {
        state.lanes.parked_mut().map(|parked| &mut parked.queue)
    } else {
        None
    }
}

/// Say on the card why the title in front waits. Nothing changes when none does.
pub(crate) fn say(state: &Rc<RefCell<PlayerState>>, why: &Waits) {
    let mut state = state.borrow_mut();
    let waits = state
        .current_url
        .as_deref()
        .is_some_and(okp_core::jellyfin::is_resume_placeholder);
    if waits {
        put_on_card(&mut state, why);
    }
}

fn put_on_card(state: &mut PlayerState, why: &Waits) {
    let text = why.text();
    state.last_load_diagnostic = Some(okp_core::playback_failure::PlaybackFailureDiagnostic {
        title: "You stopped in a Jellyfin title".to_owned(),
        message: text.clone(),
        ..okp_core::playback_failure::PlaybackFailureDiagnostic::application(text)
    });
}

/// Whether `url` is a row that waits for its account. It cannot load, so what plays goes on
/// and the library is asked for it.
pub(crate) fn opens_later(state: &Rc<RefCell<PlayerState>>, url: &str) -> bool {
    if !okp_core::jellyfin::is_resume_placeholder(url) {
        return false;
    }
    let (library, chosen) = {
        let state = state.borrow();
        let chosen = Chosen {
            row: PlaylistItem::Url(url.to_owned()),
            choice: state.last_choice.last(),
        };
        (state.library.upgrade(), chosen)
    };
    if !refused_at_once(&state.borrow(), url) {
        state.borrow_mut().title_asked = Some(chosen.clone());
    }
    if let Some(library) = library {
        library.retry_queue(chosen);
    }
    true
}

/// Whether `url` is a row that nobody can be asked for now: in a private session, or without a
/// sign-in. A click on it only says so. It is no choice, and what was chosen before still opens.
pub(crate) fn refused_at_once(state: &PlayerState, url: &str) -> bool {
    okp_core::jellyfin::is_resume_placeholder(url)
        && !state
            .library
            .upgrade()
            .is_some_and(|library| library.can_ask_for_a_title())
}

/// Nobody is asked for the title `chosen` any more, or for any when it is `None`. When nothing
/// plays, the queue had stayed only for it.
pub(crate) fn title_given_up(state: &mut PlayerState, chosen: Option<&Chosen>) {
    if chosen.is_some_and(|chosen| !chosen.is_last(state)) {
        return;
    }
    let waiting = title_on_its_way(state);
    state.title_asked = None;
    if waiting && !crate::playback::has_loaded_media_state(state) {
        state.playlist.closed();
    }
}

/// Whether the last choice is a title of this queue that still waits. Its row gets another address
/// when the server answers.
pub(crate) fn title_on_its_way(state: &PlayerState) -> bool {
    let asked = state.title_asked.as_ref();
    asked.is_some_and(|chosen| {
        chosen.is_last(state) && state.playlist.list().items().contains(&chosen.row)
    })
}

/// Retry for a restored title that did not load. An ordinary open would replace the queue and
/// start it from the beginning.
pub(crate) fn retry(state: &Rc<RefCell<PlayerState>>, url: &str) -> bool {
    open_again(state, url, true)
}

/// A title whose address came during a private session waits on its `Waits::Ready` card.
/// One that played and broke off keeps its failure card until the viewer presses Play or Retry.
pub(crate) fn open_answered(state: &Rc<RefCell<PlayerState>>, url: &str) -> bool {
    let ready = {
        let state = state.borrow();
        state.media_load_state == network_media::MediaLoadState::Failed
            && state
                .last_load_diagnostic
                .as_ref()
                .is_some_and(|card| card.message == Waits::Ready.text())
    };
    ready && open_again(state, url, false)
}

/// The saved copy of `url` failed. A restored video goes on from the network with its queue.
/// The viewer chose nothing, so a video removed from History stays removed.
pub(crate) fn goes_on_without_copy(state: &Rc<RefCell<PlayerState>>, url: &str) -> bool {
    open_again(state, url, false)
}

/// History waits for a Playing report. Play can precede a load failure,
/// and must survive both Retry and setting the film aside under a song.
pub(crate) fn restored_wants_play(state: &PlayerState) -> bool {
    let requested = state.played_while_loading == Some(state.source_generation);
    (!state.history.awaiting_play() || requested) && !state.history.is_held()
}

fn open_again(state: &Rc<RefCell<PlayerState>>, url: &str, chosen: bool) -> bool {
    let plays = chosen && restored_wants_play(&state.borrow());
    if open_page_in_front(state, None, chosen) {
        return true;
    }
    if okp_core::jellyfin::is_resume_placeholder(url) {
        return false;
    }
    let found = {
        let state = state.borrow();
        let row = current_row(&state, &PlaylistItem::Url(url.to_owned()));
        row.and_then(|row| state.queue_resume.place_of(&row).map(|place| (row, place)))
    };
    let Some((row, mut place)) = found else {
        return false;
    };
    let mut private = state.borrow().queue_resume.is_private_place(&row);
    if is_video(&row) {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        // One that a private session chose is not public for being tried again.
        if chosen && !state.private_session && !state.opening_from_private {
            chosen_anew(state);
            if std::mem::take(&mut private) {
                place = place_in_history(state, &row);
            }
        }
    }
    // It has played and broke off. Its place reaches the engine only once the stream is found.
    if is_page(url) {
        open_page(state, row.clone(), place, chosen);
        state.borrow_mut().queue_resume.keep_mark(&row, private);
        return true;
    }
    if load_restored(state, &row, place, plays) {
        if chosen {
            chosen_in_queue(&mut state.borrow_mut());
        }
        if plays {
            play_chosen_media(state);
        }
    }
    true
}

/// The viewer opened the current row, also when the queue had come to it by itself before. It is
/// not passed over when it fails now.
fn chosen_in_queue(state: &mut PlayerState) {
    let row = state.playlist.list().current_index();
    if let Some(open) = row.and_then(|index| state.playlist.jump(index)) {
        state.playlist.opened(open, OpenOutcome::Opened);
    }
}

/// The viewer plays the title in front themselves, so a queue of it alone may come back. A longer
/// one may hold more of a private session, or of what was forgotten.
fn chosen_anew(state: &mut PlayerState) {
    // What is being read may be of a private session, and must keep its mark.
    if !state.private_session && !state.playlist.is_opening() && state.playlist.list().len() == 1 {
        state.playlist.new_queue_opened(false);
    }
}

/// Where a public open of `row` starts: what History has, or the beginning.
pub(crate) fn place_in_history(state: &PlayerState, row: &PlaylistItem) -> f64 {
    let resumes = state.settings.resume_enabled();
    let history = &state.history;
    let place = history.restore_for_open(&history_source(row), false, resumes);
    place.resume_from.unwrap_or(0.0)
}

/// The source History knows a row by.
pub(crate) fn history_source(row: &PlaylistItem) -> PlaylistItem {
    match row {
        PlaylistItem::Url(url) => PlaylistItem::Url(okp_core::url_start::url_identity(url)),
        PlaylistItem::Local(_) => row.clone(),
    }
}

/// What is under a song, or about to come back from there, when History is not told of it. Its
/// return is no new open of the viewer's.
pub(crate) fn kept_out_row(
    state: &PlayerState,
    queue: &SessionPlaylist,
) -> Option<(PlaylistItem, HistoryMarks)> {
    let source = history_source(queue.list().current()?);
    let marks = state.history.marks(&source);
    (marks != HistoryMarks::default()).then_some((source, marks))
}

/// Whether History keeps `row`: not a film of the library, which has places of its own.
fn is_kept_in_history(row: &PlaylistItem) -> bool {
    !matches!(row, PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url))
}

/// What was removed from History, or all of it, held the media that is parked: it stays out until
/// the viewer opens it anew, and starts at its beginning unless it had come to its place.
fn forget_parked_media(state: &mut PlayerState) {
    let Some(parked) = state.lanes.parked_mut() else {
        return;
    };
    let Some(row) = parked
        .queue
        .list()
        .current()
        .filter(|row| is_kept_in_history(row))
    else {
        return;
    };
    state.history.suppress_source(&history_source(row));
    if !parked.arrived {
        parked.position = 0.0;
    }
}

/// The client gave `streams` for the rows it was `asked` for. The title that waited loads
/// paused at its place, and a row the viewer has `chosen` plays, unless something else was
/// opened since. Returns the address that loads.
pub(crate) fn answered(
    state: &Rc<RefCell<PlayerState>>,
    asked: &JellyfinRows,
    streams: Vec<String>,
    chosen: Option<Chosen>,
) -> Option<String> {
    if state.borrow().private_session {
        return None; // asked again when it ends
    }
    let (mut start, chosen) = {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let chosen = chosen.filter(|chosen| chosen.is_last(state));
        let Some(answered) = state
            .queue_resume
            .answered(asked, streams, state.playlist.list())
        else {
            if let Some(chosen) = &chosen {
                title_given_up(state, Some(chosen));
            }
            return None;
        };
        let mut plays = None;
        for (row, stream) in answered.rows {
            let (PlaylistItem::Url(old), PlaylistItem::Url(new)) = (&row, &stream) else {
                continue;
            };
            let mut stays = false;
            if state.current_url.as_ref() == Some(old) {
                state.current_url = Some(new.clone());
                state.retry_load_source = Some(network_media::LoadFailureSource::url(new.clone()));
                // It stays on its card also when the viewer asked for it. To open it would fail,
                // and cost its place and the queue of the next start.
                stays = okp_core::jellyfin::is_unavailable_playlist_stream(new);
                put_on_card(state, if stays { &Waits::Gone } else { &Waits::Ready });
            }
            if !stays && chosen.as_ref().is_some_and(|chosen| chosen.row == row) {
                plays = Some(stream.clone());
            }
            state.playlist.authorized_row(&row, stream);
        }
        if let Some(chosen) = &chosen {
            title_given_up(state, Some(chosen));
        }
        (answered.start, plays)
    };
    // Rows of another account stay as they are.
    say(state, &Waits::OtherAccount);
    if chosen.is_some() && chosen.as_ref() != state.borrow().playlist.list().current() {
        start = None; // the viewer asked for another one
    }
    if let Some(position) = start {
        let current = state.borrow().playlist.list().current().cloned()?;
        let loaded = load_for_startup(state, &current, position);
        return loaded.then(|| address(current)).flatten();
    }
    let chosen = chosen?;
    let index = {
        let state = state.borrow();
        let items = state.playlist.list().items();
        items.iter().position(|item| *item == chosen)?
    };
    crate::playlist_ops::opens_late(state, || jump_playlist_index(state, index))
        .then(|| address(chosen))
        .flatten()
}

fn address(item: PlaylistItem) -> Option<String> {
    match item {
        PlaylistItem::Url(url) => Some(url),
        PlaylistItem::Local(_) => None,
    }
}

/// Where the open title is, for a queue that is kept. While a seek waits for a server that has gone the
/// clock is at the target, and nobody has been there.
pub(crate) fn place_to_keep(mpv: &Mpv) -> Option<f64> {
    let at = mpv.observed_playback_state().time_pos?;
    Some(mpv.place_before_seek().unwrap_or(at))
}

/// Capture the same queue for the real close and for tests of the bounded handoff.
#[cfg(test)]
pub(crate) fn save_queue_for_next_start(
    state: &Rc<RefCell<PlayerState>>,
    grace: Duration,
) -> Option<std::thread::JoinHandle<()>> {
    save_on_close(state, |side, front, was_playing| {
        side.quit_with_play_on(front, grace, was_playing)
    })
}

pub(crate) fn flush_queue_for_next_start(
    state: &Rc<RefCell<PlayerState>>,
    deadline: Instant,
) -> Option<std::thread::JoinHandle<()>> {
    save_on_close(state, |side, front, was_playing| {
        side.quit_after_flush(
            front,
            deadline,
            crate::save_video::SHUTDOWN_GRACE / 2,
            was_playing,
        )
    })
}

fn save_on_close(
    state: &Rc<RefCell<PlayerState>>,
    quit: impl FnOnce(
        &mut okp_session::queue_handoff::ShellQueueResume,
        &FrontQueue<'_>,
        bool,
    ) -> Option<std::thread::JoinHandle<()>>,
) -> Option<std::thread::JoinHandle<()>> {
    let mut state = state.borrow_mut();
    let state = &mut *state;
    follow_place(state);
    settle_put_away(state);
    if let Some(away) = state.put_away.take() {
        // The private session is on, or something of it is still open. This queue is from before.
        if let Some(row) = away.row() {
            state
                .queue_resume
                .give_back(row.clone(), away.position, false);
        }
        let front = FrontQueue {
            playlist: away.queue.for_next_start(),
            lane: away.lane,
            source: None,
            position: None,
            private_session: false,
            resume_enabled: state.settings.resume_enabled(),
        };
        return quit(&mut state.queue_resume, &front, false);
    }
    // A song may play over a film that could not open yet. The film is the one that has not
    // had its turn, so it comes back.
    let waits = parked_title_waits(state);
    if let Some(parked) = state.lanes.parked().filter(|_| waits)
        && let Some(film) = parked.queue.list().current()
        && let Some(list) = parked.queue.for_next_start()
    {
        state.queue_resume.wait(film.clone(), parked.position);
        let front = FrontQueue {
            playlist: Some(list),
            lane: parked.lane,
            source: None,
            position: None,
            private_session: state.private_session,
            resume_enabled: state.settings.resume_enabled(),
        };
        return quit(&mut state.queue_resume, &front, false);
    }
    let loaded = state.media_load_state == network_media::MediaLoadState::Playing;
    let source = (loaded || state.media_load_state == network_media::MediaLoadState::Loading)
        .then(|| current_history_source(state))
        .flatten();
    // While a file loads, the engine can still show the time of the one before.
    let playback = state.mpv.as_ref().filter(|_| loaded);
    let position = playback.and_then(place_to_keep);
    let position = if source.as_ref().is_some_and(is_video) {
        // Until the seek to its place is asked for, the engine is at the start.
        match state.pending_resume {
            _ if plays_live_page(state) => Some(0.0),
            Some(pending) => Some(pending.target.seconds),
            None => position,
        }
    } else {
        position
    };
    let front = FrontQueue {
        playlist: state.playlist.for_next_start(),
        lane: state.lanes.active(),
        source: source.as_ref(),
        position,
        private_session: state.private_session,
        resume_enabled: state.settings.resume_enabled(),
    };
    let was_playing = !state.private_session
        && !state.remote.is_unnamed(state.source_generation)
        && playback.is_some_and(|mpv| !mpv.observed_playback_state().paused);
    let writer = quit(&mut state.queue_resume, &front, was_playing);
    if state.playlist.is_opening() {
        state.queue_resume.kept_rows(state.playlist.list());
    }
    writer
}

/// The viewer removed `source` from History: a queue that holds it is not kept.
pub(crate) fn forget_source(state: &mut PlayerState, source: &PlaylistItem) {
    state.queue_resume.forget_saved(source); // the player may be closing
    if let PlaylistItem::Local(path) = source {
        state.queue_resume.forget_public_local_file(path);
    }
    forget_queues(state, |queue| {
        queue.may_gain_rows() || okp_core::queue_resume::contains_source(queue.list(), source)
    });
    if current_history_source(state).is_some_and(|front| same_video(&front, source)) {
        forget_place_to_open_at(state);
        forget_waiting_front(state);
    }
    let parked = state.lanes.parked();
    let parked = parked.and_then(|parked| parked.queue.list().current());
    if parked.is_some_and(|row| is_kept_in_history(row) && same_video(row, source)) {
        forget_parked_media(state);
        forget_waiting_parked(state);
    }
    if let Some(away) = &mut state.put_away
        && away.row().is_some_and(|row| same_video(row, source))
    {
        away.begins_at_its_start();
    }
}

/// The viewer chose a play mode, which counts for the queue that is put away too. A song has its
/// own modes.
pub(crate) fn change_play_mode(state: &mut PlayerState, change: impl Fn(&mut SessionPlaylist)) {
    change(&mut state.playlist);
    let active = state.lanes.active();
    if let Some(PutAway { aside: away, .. }) = &mut state.put_away
        && away.lane == active
    {
        change(&mut away.queue);
    }
}

/// The file `source` is gone: its rows leave every queue, and the others stay.
pub(crate) fn drop_file(state: &mut PlayerState, source: &PlaylistItem) {
    state.playlist.file_left(source);
    drop_from_put_away(state, source);
    if let Some(parked) = state.lanes.parked_mut() {
        parked.queue.read_without(source);
    }
    crate::music_lane::drop_parked_rows(state, |row| row == source);
    if let Some(library) = state.library.upgrade() {
        library.forget_rows(|row| row == source);
    }
}

/// The local file `gone` went to the Trash. It costs a queue that nobody has seen, or that waits on
/// disk, only its own rows. The queues that are shown have lost them in [`drop_file`].
pub(crate) fn file_left(state: &mut PlayerState, gone: &Path) {
    state.queue_resume.file_left(gone);
}

/// The file `source` is gone, also from the queue that is put away.
fn drop_from_put_away(state: &mut PlayerState, source: &PlaylistItem) {
    if let Some(away) = &mut state.put_away {
        away.aside.queue.file_left(source);
    }
}

/// The history was cleared. A title that only waits starts at its beginning: its place was part
/// of the history. One that is loaded stays where it is on screen.
pub(crate) fn forget_places(state: &mut PlayerState) {
    forget_place_to_open_at(state);
    forget_waiting_front(state);
    forget_parked_media(state);
    forget_waiting_parked(state);
    if let Some(away) = &mut state.put_away {
        away.begins_at_its_start();
    }
}

/// The same video, whichever address it was opened by.
fn same_video(row: &PlaylistItem, source: &PlaylistItem) -> bool {
    let alone = okp_core::playlist::Playlist::from_items(vec![row.clone()], None, false);
    same_row(row, source) || okp_core::queue_resume::contains_source(&alone, source)
}

fn forget_waiting_front(state: &mut PlayerState) {
    if title_waits(state)
        && let Some(row) = current_history_source(state)
    {
        if page_waits(state) {
            show_waiting_page(state, row, 0.0); // the card names the place
        } else {
            state.queue_resume.restoring(row, 0.0);
            state.pending_resume = None; // it may be on its way there already
        }
    }
}

fn forget_waiting_parked(state: &mut PlayerState) {
    if parked_title_waits(state)
        && let Some(parked) = state.lanes.parked_mut()
    {
        parked.position = 0.0;
    }
}

/// The addresses that are loaded, or set aside after they were. The player goes on with them
/// where they are.
pub(crate) fn open_films(state: &PlayerState) -> Vec<String> {
    let front = state.current_url.clone().filter(|_| !title_waits(state));
    let parked = state.lanes.parked().filter(|_| !parked_title_waits(state));
    let parked = parked.and_then(|parked| match parked.queue.list().current()? {
        PlaylistItem::Url(url) => Some(url.clone()),
        PlaylistItem::Local(_) => None,
    });
    front.into_iter().chain(parked).collect()
}

/// Something was removed from History: keep the queues of both lanes that match away from the
/// next start. What a queue that is still coming back holds is not known yet, so it is dropped.
pub(crate) fn forget_queues(state: &mut PlayerState, forgets: impl Fn(&SessionPlaylist) -> bool) {
    state.queue_resume.discard_unread();
    if forgets(&state.playlist) {
        state.playlist.keep_from_next_start();
        state.queue_resume.discard_kept();
    }
    // What a queue that is held but was not shown contains is not known either.
    if state
        .put_away
        .as_ref()
        .is_none_or(|away| forgets(&away.queue))
    {
        state.queue_resume.discard_held_waiting();
        if let Some(away) = &mut state.put_away {
            away.aside.queue.keep_from_next_start();
        }
    }
    let waits = parked_title_waits(state);
    if let Some(parked) = state.lanes.parked_mut()
        && forgets(&parked.queue)
    {
        parked.queue.keep_from_next_start();
        if waits {
            state.queue_resume.discard_kept();
        }
    }
}

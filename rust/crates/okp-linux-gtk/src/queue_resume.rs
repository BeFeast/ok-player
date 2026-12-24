//! Up Next across a restart of the player (#993, #1313).
//!
//! What is kept, what is dropped and the file are `okp_core::queue_handoff`'s and
//! `okp_core::queue_resume`'s. This module loads the queue that came back, paused, and says what
//! is in front when the window closes. Of the two lanes only the one in front is kept.
//!
//! A queue that stopped in a Jellyfin title is shown at once, with a card that says what it
//! waits for. The library page asks the server when it is signed in (`resumed_queue`).

use super::*;
use okp_session::queue_handoff::{FrontQueue, JellyfinRows};

/// The process started; `explicit` when its command line named anything at all.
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
    /// `chosen_open_serial` then: whatever the viewer opens later wins.
    serial: u64,
}

/// Show the queue of the last start once it has been read, unless something else was opened
/// meanwhile. Returns whether its current item is loading.
pub(crate) fn poll_queue_resume(state: &Rc<RefCell<PlayerState>>) -> bool {
    let queue = {
        let mut state = state.borrow_mut();
        if state.mpv.is_none() {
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
    let jellyfin_rows = queue.unavailable_jellyfin_rows();
    let position = queue.position;
    if queue.current_is_jellyfin() {
        if let Some(row) = show_queue(state, queue, jellyfin_rows) {
            wait_for_account(state, row, position);
        }
        return false;
    }
    let Some(current) = queue.current_source(&jellyfin_rows) else {
        return false;
    };
    if !load_restored(state, &current, position) {
        return false;
    }
    show_queue(state, queue, jellyfin_rows);
    let library = state.borrow().library.upgrade();
    if let Some(library) = library {
        library.resume_queue(None);
    }
    true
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

/// Load `current` paused at `position`.
fn load_restored(state: &Rc<RefCell<PlayerState>>, current: &PlaylistItem, position: f64) -> bool {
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
    let loaded = load_playlist_item(state, current.clone(), false);
    let mut state = state.borrow_mut();
    state.next_launch_directives = None;
    state.lane_start = None;
    state.lane_opening = false;
    // The load itself starts at the position.
    state.pending_resume = None;
    if loaded {
        state.history.restored_item_loads();
    }
    // Also after a refusal: its place is not lost, and Retry opens it there.
    state.queue_resume.restoring(current.clone(), position);
    loaded
}

/// `row`, the current one, came back from the last start and its account is not there: the
/// player shows it and says so. It opens `position` seconds in once the account is.
pub(crate) fn wait_for_account(state: &Rc<RefCell<PlayerState>>, row: PlaylistItem, position: f64) {
    let library = {
        let mut state = state.borrow_mut();
        let PlaylistItem::Url(url) = &row else {
            return;
        };
        state.current_file = None;
        state.current_url = Some(url.clone());
        state.media_load_state = network_media::MediaLoadState::Failed;
        state.retry_load_source = Some(network_media::LoadFailureSource::url(url.clone()));
        state.queue_resume.wait(row, position);
        state.library.upgrade()
    };
    say(state, &Waits::SignIn);
    if let Some(library) = library {
        library.queue_waits();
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
            serial: state.chosen_open_serial,
        };
        (state.library.upgrade(), chosen)
    };
    if let Some(library) = library {
        library.retry_queue(chosen);
    }
    true
}

/// Retry for a restored title that did not load. An ordinary open would replace the queue and
/// start it from the beginning.
pub(crate) fn retry(state: &Rc<RefCell<PlayerState>>, url: &str) -> bool {
    let row = PlaylistItem::Url(url.to_owned());
    let place = {
        let state = state.borrow();
        state
            .queue_resume
            .place_of(&row)
            .filter(|_| state.playlist.list().current() == Some(&row))
    };
    let Some(place) = place.filter(|_| !okp_core::jellyfin::is_resume_placeholder(url)) else {
        return false;
    };
    load_restored(state, &row, place);
    true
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
    let (start, chosen) = {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let answered = state
            .queue_resume
            .answered(asked, streams, state.playlist.list())?;
        let chosen = chosen
            .filter(|chosen| chosen.serial == state.chosen_open_serial && !state.private_session);
        let mut plays = None;
        for (row, stream) in answered.rows {
            let (PlaylistItem::Url(old), PlaylistItem::Url(new)) = (&row, &stream) else {
                continue;
            };
            if state.current_url.as_ref() == Some(old) {
                state.current_url = Some(new.clone());
                state.retry_load_source = Some(network_media::LoadFailureSource::url(new.clone()));
                let gone = okp_core::jellyfin::is_unavailable_playlist_stream(new);
                put_on_card(state, if gone { &Waits::Gone } else { &Waits::Ready });
            }
            if chosen.as_ref().is_some_and(|chosen| chosen.row == row) {
                plays = Some(stream.clone());
            }
            state.playlist.authorized_row(&row, stream);
        }
        (answered.start, plays)
    };
    // Rows of another account stay as they are.
    say(state, &Waits::OtherAccount);
    if let Some(position) = start {
        let current = state.borrow().playlist.list().current().cloned()?;
        let loaded = load_restored(state, &current, position);
        return loaded.then(|| address(current)).flatten();
    }
    let chosen = chosen?;
    let index = {
        let state = state.borrow();
        let items = state.playlist.list().items();
        items.iter().position(|item| *item == chosen)?
    };
    jump_playlist_index(state, index)
        .then(|| address(chosen))
        .flatten()
}

fn address(item: PlaylistItem) -> Option<String> {
    match item {
        PlaylistItem::Url(url) => Some(url),
        PlaylistItem::Local(_) => None,
    }
}

/// The window closes: hand the queue in front to a thread that writes it, or drop what an
/// earlier start left. Nothing is written once `grace` has passed.
pub(crate) fn save_queue_for_next_start(
    state: &Rc<RefCell<PlayerState>>,
    grace: Duration,
) -> Option<std::thread::JoinHandle<()>> {
    let mut state = state.borrow_mut();
    let state = &mut *state;
    let loaded = state.media_load_state == network_media::MediaLoadState::Playing;
    let source = (loaded || state.media_load_state == network_media::MediaLoadState::Loading)
        .then(|| current_history_source(state))
        .flatten();
    // While a file loads, the engine can still show the time of the one before.
    let position = loaded
        .then(|| state.mpv.as_ref()?.observed_playback_state().time_pos)
        .flatten();
    let front = FrontQueue {
        playlist: state.playlist.for_next_start(),
        lane: state.lanes.active(),
        source: source.as_ref(),
        position,
        private_session: state.private_session,
        resume_enabled: state.settings.resume_enabled(),
    };
    state.queue_resume.quit(&front, grace)
}

/// The viewer removed `source` from History: a queue that holds it is not kept.
pub(crate) fn forget_source(state: &mut PlayerState, source: &PlaylistItem) {
    forget_queues(state, |queue| {
        queue.is_reading() || okp_core::queue_resume::contains_source(queue.list(), source)
    });
}

/// Something was removed from History: keep the queues of both lanes that match away from the
/// next start. What a queue that is still coming back holds is not known yet, so it is dropped.
pub(crate) fn forget_queues(state: &mut PlayerState, forgets: impl Fn(&SessionPlaylist) -> bool) {
    state.queue_resume.discard_unread();
    if forgets(&state.playlist) {
        state.playlist.keep_from_next_start();
        state.queue_resume.discard_kept();
    }
    if let Some(parked) = state.lanes.parked_mut()
        && forgets(&parked.queue)
    {
        parked.queue.keep_from_next_start();
    }
}

//! Up Next across a restart of the player (#993, #1313).
//!
//! What is kept, what is dropped and the file are `okp_core::queue_handoff`'s and
//! `okp_core::queue_resume`'s. This module loads the queue that came back, paused, and says what
//! is in front when the window closes. Of the two lanes only the one in front is kept.

use super::*;
use okp_session::queue_handoff::FrontQueue;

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

/// Show the queue of the last start once it has been read, unless something else was opened
/// meanwhile. Returns whether it is loading.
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
    // Jellyfin rows stay in Up Next as unavailable: nothing authorizes them again yet (#1476).
    let jellyfin_rows = queue.unavailable_jellyfin_rows();
    let Some(current) = queue.current_source(&jellyfin_rows) else {
        return false;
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
    let (position, lane) = (queue.position, queue.lane());
    {
        let mut state = state.borrow_mut();
        state.next_launch_directives = Some(LaunchDirectives {
            resume_seconds: Some(position),
            ..LaunchDirectives::default()
        });
        state.lane_start = Some(position);
        state.lane_opening = true;
    }
    let loaded = load_playlist_item(state, current, false);
    let mut state = state.borrow_mut();
    let state = &mut *state;
    state.next_launch_directives = None;
    state.lane_start = None;
    state.lane_opening = false;
    // The load itself starts at the position.
    state.pending_resume = None;
    if !loaded {
        return false;
    }
    state
        .history
        .restored(&mut state.playlist, queue, jellyfin_rows);
    state.lanes.started(lane, None);
    state.queue_resume.restoring(position);
    true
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
    }
    if let Some(parked) = state.lanes.parked_mut()
        && forgets(&parked.queue)
    {
        parked.queue.keep_from_next_start();
    }
}

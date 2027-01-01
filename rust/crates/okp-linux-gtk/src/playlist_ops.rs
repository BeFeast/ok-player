use super::*;
use okp_core::url_resolver::youtube_playlist::{self, PlaylistPage};
use okp_core::url_resolver::{self, UrlResolveError};
use okp_core::url_start::{UrlStart, split_start_time};
use okp_core::web_stream::WebEnd;
use okp_session::history::EngineReport;
use okp_session::url_resolve::{SignedMetadataLoad, SignedMetadataStatus, SignedOpenMetadata};

pub(crate) const fn select_codec_environment(
    native_fedora_rpm: bool,
    flatpak: bool,
) -> okp_core::playback_failure::CodecEnvironment {
    use okp_core::playback_failure::CodecEnvironment;

    if native_fedora_rpm {
        CodecEnvironment::FedoraRpm
    } else if flatpak {
        CodecEnvironment::Flatpak
    } else {
        CodecEnvironment::System
    }
}

fn configured_codec_environment() -> okp_core::playback_failure::CodecEnvironment {
    select_codec_environment(
        option_env!("OKP_FEDORA_RPM") == Some("1"),
        env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").is_file(),
    )
}

/// Record a network-source load failure: transition the transport-surface model to
/// `Failed`, remember the URL for Retry, and store the short copyable reason. The
/// the in-canvas failure card can offer Retry and Copy details.
pub(crate) fn set_load_failure(state: &Rc<RefCell<PlayerState>>, url: String, reason: String) {
    let mut state = state.borrow_mut();
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(network_media::LoadFailureSource::url(url));
    state.last_load_diagnostic =
        Some(okp_core::playback_failure::PlaybackFailureDiagnostic::application(reason));
}

/// Record a local-file load failure. The path replaces any previous retry source so
/// the card can replay the failed local file without reviving a stale stream.
pub(crate) fn set_local_load_failure(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    reason: String,
) {
    let mut state = state.borrow_mut();
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(network_media::LoadFailureSource::local(path));
    state.last_load_diagnostic =
        Some(okp_core::playback_failure::PlaybackFailureDiagnostic::application(reason));
}

/// Apply an `EndFile::Error` the engine fired asynchronously (a load command returned
/// `Ok`, then mpv rejected the source later — e.g. a 404 stream). The pump snapshots
/// the ended source's path/URL in the event; when it no longer matches the current
/// source (URL A failed, then the user started URL B before the next poll drained the
/// queue), the error belongs to A and must not fail B or arm the dialog with A's
/// reason. If no source is current anymore, the event is stale even when mpv omitted
/// the ended path. A `None` ended path only falls back to applying while a source is
/// active, so a missing tag never under-reports a genuine failure.
pub(crate) fn apply_endfile_error(
    state: &Rc<RefCell<PlayerState>>,
    error: std::ffi::c_int,
    ended_entry: Option<i64>,
    ended_path: Option<&str>,
    diagnostic_messages: &[String],
) {
    eprintln!("libmpv ended the source with error {error}");
    if let Some(marker) =
        apply_endfile_error_with_marker(state, error, ended_entry, ended_path, diagnostic_messages)
    {
        eprintln!("{marker}");
    }
}

/// Whether the queue goes on by itself to a row that can open. When none can, the player would
/// close without a word: the card of the title that failed says why, and Up Next stays.
fn another_row_follows(state: &PlayerState) -> bool {
    use okp_core::jellyfin::{is_resume_placeholder, is_unavailable_playlist_stream};
    let opens = |item: &PlaylistItem| match item {
        PlaylistItem::Url(url) => {
            !is_resume_placeholder(url) && !is_unavailable_playlist_stream(url)
        }
        PlaylistItem::Local(_) => true,
    };
    state.playlist.list().auto_advance_matching(opens).is_some()
}

pub(crate) fn apply_endfile_error_with_marker(
    state: &Rc<RefCell<PlayerState>>,
    error: std::ffi::c_int,
    ended_entry: Option<i64>,
    ended_path: Option<&str>,
    diagnostic_messages: &[String],
) -> Option<String> {
    let saved_failure = state
        .borrow()
        .current_url
        .as_deref()
        .and_then(okp_core::jellyfin::saved_open_failure);
    // A network failure also withdraws the ticket. Only a confirmed refusal has a
    // saved diagnostic, and the session excludes account hours and explicit opens.
    if saved_failure.is_some() && !is_stale_source_event(state, ended_entry, ended_path) {
        let skip = {
            let state = state.borrow();
            current_history_source(&state)
                .is_some_and(|item| state.playlist.skips_failed_load(&item))
                && another_row_follows(&state)
        };
        if skip {
            advance_playlist_on_eof(state);
            return None;
        }
    }
    let away = || {
        let state = state.borrow();
        okp_core::jellyfin::server_unavailable(state.current_url.as_deref()?)
    };
    let diagnostic = saved_failure.or_else(away).unwrap_or_else(|| {
        okp_core::playback_failure::diagnose_mpv_failure(
            error,
            diagnostic_messages,
            configured_codec_environment(),
        )
    });
    let fatal_marker = (diagnostic.kind
        == okp_core::playback_failure::PlaybackFailureKind::MissingCodec)
        .then(|| {
            okp_core::playback_failure::format_decoder_fatal_marker(
                okp_core::playback_failure::DecoderFatalOrigin::EndFileError(error),
                &diagnostic,
            )
        });
    if apply_endfile_diagnostic(state, ended_entry, ended_path, diagnostic) {
        fatal_marker
    } else {
        None
    }
}

pub(crate) fn apply_endfile_eof_diagnostic(
    state: &Rc<RefCell<PlayerState>>,
    ended_entry: Option<i64>,
    ended_path: Option<&str>,
    diagnostic_messages: &[String],
) -> bool {
    let Some(marker) = apply_endfile_eof_diagnostic_with_marker(
        state,
        ended_entry,
        ended_path,
        diagnostic_messages,
    ) else {
        return false;
    };
    eprintln!("{marker}");
    true
}

pub(crate) fn apply_endfile_eof_diagnostic_with_marker(
    state: &Rc<RefCell<PlayerState>>,
    ended_entry: Option<i64>,
    ended_path: Option<&str>,
    diagnostic_messages: &[String],
) -> Option<String> {
    let diagnostic = okp_core::playback_failure::diagnose_mpv_eof(
        diagnostic_messages,
        configured_codec_environment(),
    )?;
    let fatal_marker = okp_core::playback_failure::format_decoder_fatal_marker(
        okp_core::playback_failure::DecoderFatalOrigin::EndFileEof,
        &diagnostic,
    );
    apply_endfile_diagnostic(state, ended_entry, ended_path, diagnostic).then_some(fatal_marker)
}

/// Diagnose a decoder message libmpv logged while the source was open.
///
/// Deliberately non-fatal. libmpv logs a decoder problem without saying which
/// stream it belongs to, so the message can describe a stream the user is not
/// watching while the selected streams decode fine. A player that stops
/// playable media is a worse defect than a missing diagnostic, so this path
/// only produces a notice to surface: it neither fails the source nor stops
/// playback. `apply_endfile_eof_diagnostic` remains the fatal path, because it
/// runs after libmpv has confirmed the file did not play.
///
/// Returns `None` when the message is benign, when no source is current, or
/// when the message belongs to a source that has already been superseded - the
/// same staleness rule `EndFile` diagnostics use, so a late warning cannot be
/// reported against media the user opened afterwards.
pub(crate) fn runtime_decoder_notice(
    state: &Rc<RefCell<PlayerState>>,
    warned_entry: Option<i64>,
    warned_path: Option<&str>,
    diagnostic_messages: &[String],
) -> Option<okp_core::playback_failure::PlaybackFailureDiagnostic> {
    let (diagnostic, marker) =
        runtime_decoder_notice_with_marker(state, warned_entry, warned_path, diagnostic_messages)?;
    eprintln!("{marker}");
    Some(diagnostic)
}

pub(crate) fn runtime_decoder_notice_with_marker(
    state: &Rc<RefCell<PlayerState>>,
    warned_entry: Option<i64>,
    warned_path: Option<&str>,
    diagnostic_messages: &[String],
) -> Option<(
    okp_core::playback_failure::PlaybackFailureDiagnostic,
    String,
)> {
    let diagnostic = okp_core::playback_failure::diagnose_mpv_runtime(
        diagnostic_messages,
        configured_codec_environment(),
    )?;
    current_load_failure_source(state)?;
    if is_stale_source_event(state, warned_entry, warned_path) {
        return None;
    }
    let marker = okp_core::playback_failure::format_decoder_notice_marker(&diagnostic);
    Some((diagnostic, marker))
}

/// Whether an engine lifecycle event carrying `event_entry` belongs to a source
/// that has already been superseded by a newer engine load (#769).
pub(crate) fn is_stale_engine_entry(
    state: &Rc<RefCell<PlayerState>>,
    event_entry: Option<i64>,
) -> bool {
    event_entry
        .zip(state.borrow().current_engine_entry)
        .is_some_and(|(event_id, current_id)| event_id < current_id)
}

/// Whether an asynchronous engine event (`EndFile`, `DecoderWarning`, ...)
/// belongs to a superseded source. Compares libmpv's `playlist_entry_id`
/// first so pathless events (when mpv has already cleared `path`) are still
/// rejected accurately (#769); falls back to path comparison only when entry
/// ids are unavailable.
pub(crate) fn is_stale_source_event(
    state: &Rc<RefCell<PlayerState>>,
    event_entry: Option<i64>,
    event_path: Option<&str>,
) -> bool {
    if is_stale_engine_entry(state, event_entry) {
        return true;
    }
    if event_entry.is_some() && state.borrow().current_engine_entry.is_some() {
        return false;
    }
    event_path.is_some_and(|path| !current_engine_path_matches(state, path))
}

/// The source the transport surface would arm Retry for right now, or `None`
/// when nothing is loaded.
pub(crate) fn current_load_failure_source(
    state: &Rc<RefCell<PlayerState>>,
) -> Option<network_media::LoadFailureSource> {
    let state = state.borrow();
    state
        .current_url
        .as_ref()
        .map(|url| network_media::LoadFailureSource::url(url.clone()))
        .or_else(|| {
            state
                .current_file
                .as_ref()
                .map(|path| network_media::LoadFailureSource::local(path.clone()))
        })
}

fn apply_endfile_diagnostic(
    state: &Rc<RefCell<PlayerState>>,
    ended_entry: Option<i64>,
    ended_path: Option<&str>,
    diagnostic: okp_core::playback_failure::PlaybackFailureDiagnostic,
) -> bool {
    let Some(current_source) = current_load_failure_source(state) else {
        eprintln!("ignoring stale EndFile diagnostic after the source was cleared");
        return false;
    };
    if is_stale_source_event(state, ended_entry, ended_path) {
        eprintln!(
            "ignoring stale EndFile diagnostic for a superseded source ({})",
            ended_path.unwrap_or_default()
        );
        return false;
    }
    let mut state = state.borrow_mut();
    end_hold(&mut state);
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(current_source);
    state.last_load_diagnostic = Some(diagnostic);
    true
}

/// Return to idle: nothing is open and Up Next is empty.
pub(crate) fn clear_loaded_media_state(state: &Rc<RefCell<PlayerState>>) {
    crate::file_choices::settle_server_film(&mut state.borrow_mut());
    retire_loaded_media(state);
    let mut state = state.borrow_mut();
    state.playlist.closed();
    state.lanes.set_loaded(false);
}

/// Retire the open source but keep Up Next as it is. No folder
/// listing is wanted any more, nor a chooser or drop open still being read.
pub(crate) fn retire_loaded_media(state: &Rc<RefCell<PlayerState>>) {
    state.borrow_mut().playlist.stop_reading();
    retire_all_but_a_read(state);
}

/// [`retire_loaded_media`] when a server or its account took the media away: a film or a folder that
/// the viewer has chosen since, and whose disk has not answered, still opens.
pub(crate) fn retire_but_the_last_choice(state: &Rc<RefCell<PlayerState>>) {
    let opening = state.borrow().playlist.is_opening();
    if opening {
        retire_all_but_a_read(state);
    } else {
        retire_loaded_media(state);
    }
}

/// The same when the viewer did not end it: what they have chosen meanwhile, and is still being read,
/// opens.
pub(crate) fn retire_all_but_a_read(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    end_hold(&mut state); // else nobody knows any more that the pause was the player's own
    // The history saves where it was and follows nothing.
    state.history.close();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.set_media_source(None);
        mpv.forget_audio_metadata(); // also of a song that played to its end
    }
    state.current_file = None;
    state.current_url = None;
    state.server_subtitles.clear();
    state.server_film.close_stored();
    state.replay_engine_path = None;
    state.replay_cache_pin = None;
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::NotApplicable;
    state.current_video_dimensions = None;
    advance_source_generation(&mut state, None, None);
    state.replay_on_reach.clear();
    state.thumbnail_request_key = None;
    state.chapters_snapshot.clear();
    state.pending_subtitles.clear();
    state.pending_resume = None;
    state.pending_launch_tracks = None;
    if !state.playlist.is_opening() {
        state.next_launch_directives = None;
    }
    state.pending_preferences = None;
    state.pending_speed = None;
    state.video_transform.reset();
    state.ab_loop = AbLoopState::default();
    state.karaoke.begin_source();
    // Reset the transport-surface model: nothing is loading or failed anymore.
    state.media_load_state = network_media::MediaLoadState::Idle;
    state.retry_load_source = None;
    state.last_load_diagnostic = None;
}

pub(crate) fn current_history_source(state: &PlayerState) -> Option<PlaylistItem> {
    state
        .current_file
        .as_ref()
        .map(|path| PlaylistItem::Local(path.clone()))
        .or_else(|| {
            state
                .current_url
                .as_ref()
                .map(|url| PlaylistItem::Url(url.clone()))
        })
}

pub(crate) fn load_media_url(state: &Rc<RefCell<PlayerState>>, url: String) {
    let from = split_start_time(&url).start;
    if crate::queue_resume::plays_waiting_page(state, &url, from) {
        return;
    }
    if is_media_url(&url) {
        choose(state);
    }
    load_media_url_with_intent(
        state,
        url,
        okp_core::history::HistoryOpenIntent::Explicit,
        true,
    );
}

/// Open a URL an `ok-player:` link names. Exactly the ordinary URL open, except that a direct
/// media URL never arms the replay cache: the file streams from the server the page points
/// at, and a background copy of it would only duplicate that. A page URL keeps the usual
/// replay behaviour.
pub(crate) fn load_link_url(state: &Rc<RefCell<PlayerState>>, url: String) {
    if crate::queue_resume::plays_waiting_page(state, &url, split_start_time(&url).start) {
        return;
    }
    let arm_replay = !ok_player_uri::is_direct_media_url(&url);
    load_media_url_with_intent(
        state,
        url,
        okp_core::history::HistoryOpenIntent::Explicit,
        arm_replay,
    );
}

fn load_media_url_with_intent(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    intent: okp_core::history::HistoryOpenIntent,
    arm_replay: bool,
) {
    let private = {
        let state = state.borrow();
        state.private_session || state.opening_from_private
    };
    open_url_with_intent(state, split_start_time(&url), intent, arm_replay, private);
}

/// Pictures of the chapters and of the timeline are kept on the disk only for a file that History
/// may name. Those of the saved copy of a page are not: nothing would delete them with its entry.
pub(crate) fn keep_pictures_with_history(state: &mut PlayerState) {
    // What was open in a private session carries its mark, so History would not record it. What
    // waits for Play may never be recorded.
    let ordinary = current_history_source(state)
        .is_some_and(|source| state.history.keeps_pictures_of(&source));
    let next = state.current_file.as_ref().filter(|_| ordinary);
    if state.kept_pictures.as_ref() != next {
        let next = next.cloned();
        thumbnails::keep_pictures_of(state.kept_pictures.as_deref(), next.as_deref());
        state.kept_pictures = next;
        state.thumbnail_request_key = None; // the chapters get theirs from the other place
    }
}

/// Look pages up without the viewer's YouTube sign-in from now on, or with it again. A switch
/// ends what the resolver has under way with it, so only a change is one.
pub(crate) fn look_up_in_private(state: &mut PlayerState, private: bool) {
    if state.url_resolver.is_private() != private {
        state.url_resolver.set_private(private);
    }
}

/// Whether a row of Up Next is looked up in private: as long as the queue of a private session
/// plays on, as in the shared session.
fn queue_is_private(state: &PlayerState) -> bool {
    state.private_session || state.playlist.is_private()
}

fn open_url_with_intent(
    state: &Rc<RefCell<PlayerState>>,
    url: UrlStart,
    intent: okp_core::history::HistoryOpenIntent,
    arm_replay: bool,
    private: bool,
) {
    let mut url = url;
    let page = PlaylistPage::parse(&url.url);
    let arm_replay = arm_replay && page.is_none();
    if let Some(page) = page {
        url.url = page.into_url();
    }
    if load_media_url_source(state, &url, intent, None, private) {
        follow_open(state, PlaylistItem::Url(url.url.clone()));
        if arm_replay {
            arm_replay_cache_candidate(state, url.url);
        }
    } else if is_playable_playlist_url(&url.url) {
        // Refused at once: the failure card belongs to the player, so a browse page would hide it.
        bring_player_forward_at_next_poll(state);
    }
}

/// Reopen a History URL through a completed local replay when one is valid. The
/// original page URL remains the logical source in every case; only the path handed to
/// libmpv differs. A cache miss or an immediately rejected local file follows the
/// ordinary streaming route.
pub(crate) fn load_history_url(state: &Rc<RefCell<PlayerState>>, url: String) -> bool {
    if !is_media_url(&url) {
        return false;
    }
    let split = split_start_time(&url);
    if crate::queue_resume::plays_waiting_page(state, &split.url, split.start) {
        return true;
    }
    choose(state);

    if !load_saved_copy(state, &split, false) {
        let private = state.borrow().private_session;
        open_url_with_intent(
            state,
            split,
            okp_core::history::HistoryOpenIntent::Explicit,
            true,
            private,
        );
    }
    true
}

/// Play the saved copy of a page, if there is a valid one. The page stays the source in
/// every case. The session's History reopen rule: only that open and the video of the last
/// start play a copy, never in a private session or while caching is off. With `keeps_queue`
/// the page is the current row of Up Next, which stays.
pub(crate) fn load_saved_copy(
    state: &Rc<RefCell<PlayerState>>,
    split: &UrlStart,
    keeps_queue: bool,
) -> bool {
    let url = &split.url;
    // The copy is of the track that yt-dlp takes by itself.
    if crate::av1_choice::saved_for_open(&state.borrow(), url) == Some(true) {
        return false;
    }
    let cached = {
        let mut state = state.borrow_mut();
        let selector = configured_url_load_options(&state.settings, url)
            .ytdl_format()
            .map(str::to_owned);
        let enabled = state.settings.replay_cache_enabled();
        let private_session = state.private_session || state.opening_from_private;
        state
            .replay_cache
            .history_replay(url, selector.as_deref(), enabled, private_session)
    };
    let Some(cached) = cached else {
        return false;
    };

    let source = PlaylistItem::Url(url.clone());
    let start = prepare_history_open_at(state, &source, split.start, false);
    let path = cached.path.clone();
    let replay_title = {
        let state = state.borrow();
        if state.private_session {
            None
        } else {
            state
                .playlist
                .entry_title(&source)
                .or_else(|| state.history.saved_url_title(url).map(str::to_owned))
        }
    };
    let result = {
        let state = state.borrow();
        let mut options = vec![("ytdl", "no".to_owned())];
        if let Some(title) = replay_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            options.push(("force-media-title", title.to_owned()));
        } else if okp_core::youtube_open::is_youtube_url(url) {
            options.push(("force-media-title", "YouTube".to_owned()));
        }
        load_new_source(&state, |mpv| match path.to_str() {
            Some(target) => mpv.load_with_file_options(target, &options),
            None => mpv.load_file_async(&path),
        })
    };
    let entry = match result {
        Some(Err(_)) => {
            drop(cached);
            state.borrow_mut().replay_cache.reject(url);
            return false;
        }
        Some(Ok(entry)) => entry,
        None => None,
    };

    let intent = okp_core::history::HistoryOpenIntent::Explicit;
    if keeps_queue {
        remember_opened_url_source(state, url.clone(), start, split.start, intent, false);
    } else {
        remember_opened_url(state, url.clone(), start, split.start, intent);
    }
    {
        let mut state = state.borrow_mut();
        state.current_engine_entry = entry;
        if let Some(mpv) = state.mpv.as_ref() {
            mpv.set_media_source(None);
        }
        state.resolved_url_title = replay_title;
        state.replay_engine_path = Some(path);
        state.replay_cache_pin = Some(cached.pin);
    }
    true
}

pub(crate) fn load_media_path(state: &Rc<RefCell<PlayerState>>, path: PathBuf) {
    if !is_media_path(&path) {
        return;
    }
    choose(state);
    let source = PlaylistItem::Local(path.clone());
    let start = prepare_history_open(state, &source);

    let result = {
        let state = state.borrow();
        load_new_source(&state, |mpv| mpv.load_file_async(&path))
    };

    match result {
        Some(Err(error)) => {
            history_open_refused(state, source);
            eprintln!("Failed to load media '{}': {error}", path.display());
            set_local_load_failure(state, path, format!("libmpv error {error}"));
            present_new_media(state);
        }
        Some(Ok(entry)) => {
            remember_opened_media_source(
                state,
                path.clone(),
                start,
                okp_core::history::HistoryOpenIntent::Explicit,
                false,
            );
            state.borrow_mut().current_engine_entry = entry;
            // Listing the file's folder can stall on a sleeping network mount or a folder of
            // thousands of entries, so it never runs here on the UI thread: the session
            // playlist plays the file at once with itself as the only Up Next item and lists
            // the folder on a thread of its own; [`poll_playlist`] folds the rest of the
            // folder in when the listing finishes (#870).
            follow_open(state, PlaylistItem::Local(path));
        }
        None => {
            remember_opened_media_source(
                state,
                path.clone(),
                start,
                okp_core::history::HistoryOpenIntent::Explicit,
                false,
            );
            follow_open(state, PlaylistItem::Local(path));
        }
    }
}

/// Ask the session history before opening `source`: the progress of the media it replaces is
/// saved, and the position it starts at comes back (the remembered one, unless a launch names
/// its own start).
pub(crate) fn prepare_history_open(
    state: &Rc<RefCell<PlayerState>>,
    source: &PlaylistItem,
) -> Option<f64> {
    prepare_history_open_at(state, source, None, false)
}

fn prepare_history_open_at(
    state: &Rc<RefCell<PlayerState>>,
    source: &PlaylistItem,
    url_start: Option<f64>,
    private: bool,
) -> Option<f64> {
    let mut state = state.borrow_mut();
    crate::file_choices::settle_server_film(&mut state);
    crate::music_lane::note_external_open(&mut state);
    let start = state
        .next_launch_directives
        .as_ref()
        .and_then(|directives| directives.resume_seconds)
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .or(url_start);
    // The caller already used queue_is_private for a queue step. A new
    // public open can still have the previous private queue in front.
    let resume_enabled = state.settings.resume_enabled();
    state
        .history
        .prepare(source, start, resume_enabled)
        .filter(|_| !private && !state.private_session && !state.opening_from_private)
}

/// The engine refused `source`: the history follows nothing now.
fn history_open_refused(state: &Rc<RefCell<PlayerState>>, source: PlaylistItem) {
    let mut state = state.borrow_mut();
    state.url_resolver.cancel();
    state.history.dispatched(
        source,
        false,
        okp_core::history::HistoryOpenIntent::Automatic,
    );
}

/// An open the playlist did not plan (History, a link, the launch of one file) replaces Up Next.
fn follow_open(state: &Rc<RefCell<PlayerState>>, item: PlaylistItem) {
    {
        let mut state = state.borrow_mut();
        state.playlist.followed_open(item, OpenOutcome::Opened);
        let private = state.private_session;
        state.playlist.new_queue_opened(private);
        let state = &mut *state;
        forget_replay_on_reach_outside(&mut state.replay_on_reach, state.playlist.list().items());
    }
    present_new_media(state);
}

/// Something new was opened: play it, on the player rather than behind a browse page.
fn present_new_media(state: &Rc<RefCell<PlayerState>>) {
    bring_player_forward_at_next_poll(state);
    play_chosen_media(state);
}

pub(crate) fn bring_player_forward_at_next_poll(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    state.player_open_serial = state.player_open_serial.wrapping_add(1);
}

/// The engine keeps `pause` from one file to the next, so media picked while another was
/// paused sat on its first frame. A step to the next or previous item does keep the pause,
/// and `pause=yes` in the user's mpv.conf still opens everything paused.
pub(crate) fn play_chosen_media(state: &Rc<RefCell<PlayerState>>) {
    let state = state.borrow();
    let opens_paused = configured_raw_mpv_options(&state.settings)
        .iter()
        .any(|(name, value)| name == "pause" && value != "no");
    if !opens_paused
        && let Some(mpv) = state.mpv.as_ref()
        && let Err(error) = mpv.set_paused(false)
    {
        eprintln!("Failed to start the opened media: {error}");
    }
}

/// Run the playlist poll on the window thread as soon as a disk check answers.
pub(crate) fn wake_for_playlist_disk(
    context: &glib::MainContext,
    state: &Rc<RefCell<PlayerState>>,
    handled: impl Fn(PlaylistPoll) + 'static,
) -> glib::JoinHandle<()> {
    let (wake, answers) = async_channel::bounded(1);
    state.borrow_mut().playlist_disk_waker = Some(Arc::new(move || {
        // One pending wakeup is enough to drain all available answers.
        let _ = wake.try_send(());
    }));
    let state = Rc::downgrade(state);
    context.spawn_local(async move {
        while answers.recv().await.is_ok() {
            let Some(state) = state.upgrade() else {
                break;
            };
            handled(poll_playlist(&state));
        }
    })
}

/// Fold finished reads into Up Next and play what they, or an end of file, call for: the
/// session playlist decides, the shell loads. Returns whether an open was played, and the toast
/// to show when a chooser or drop open found nothing playable.
pub(crate) fn poll_playlist(state: &Rc<RefCell<PlayerState>>) -> PlaylistPoll {
    let delivered = state
        .borrow()
        .m3u_opening
        .pending
        .as_ref()
        .is_some_and(|open| open.in_delivery);
    let opened_m3u = !delivered && poll_m3u_open(state);
    let ended = current_history_source(&state.borrow());
    let steps = state.borrow_mut().playlist.poll(ended.as_ref());
    let mut outcome = PlaylistPoll {
        played: opened_m3u,
        toast: state.borrow_mut().kept_notice.take(),
    };
    if state.borrow_mut().playlist.waits_for_disk(TELL_OF_DISK) {
        outcome.toast = Some(WAITING_FOR_DISK_NOTICE);
    }
    for step in steps {
        match step {
            Background::Open(open) => {
                outcome.played |= opens_late(state, || play_planned(state, open));
            }
            Background::NothingPlayable { subtitles } => {
                if !load_selected_subtitles(state, subtitles) {
                    outcome.toast = Some(state.borrow().open_nothing_message);
                }
            }
            Background::NothingNext => {
                // Repeat One without a cursor (its item left Up Next) still replays the file.
                if state.borrow().playlist.list().repeat() == RepeatMode::One {
                    outcome.played |= restart_current_file(state);
                } else if crate::queue_resume::title_on_its_way(&state.borrow()) {
                    // It opens from this queue once its server answers.
                    crate::file_choices::settle_server_film(&mut state.borrow_mut());
                    retire_loaded_media(state);
                } else {
                    // okp-core has resolved this end to no follow-up item (auto-advance is
                    // disabled, or the queue ended without Repeat=All). Retire the ended source
                    // so the shell projects the canonical idle/welcome surface.
                    clear_loaded_media_state(state);
                    if env::var_os("OKP_DEBUG_PLAYLIST_SMOKE").is_some() {
                        eprintln!("playlist-smoke: eof-idle");
                    }
                }
            }
        }
    }
    outcome
}

/// Keep the next queued YouTube track resolving while the current one plays (#1242), so Next
/// and an end-of-file advance adopt the result instead of a cold `yt-dlp` run. The session
/// decides which track ([`okp_session::queue_prefetch`]); the shell only hands over its state.
pub(crate) fn sync_queue_prefetch(state: &Rc<RefCell<PlayerState>>) {
    let mut guard = state.borrow_mut();
    let state = &mut *guard;
    let current = current_history_source(state);
    // A queue that came back, or a file that needed no lookup, says what the next one is like.
    if !state.url_resolver.is_resolving() {
        let private = names_nothing(state);
        look_up_in_private(state, private);
    }
    // Only once the engine took the current source: a URL becomes the source as its resolve
    // starts, and a prefetch then would race that open. The resolver also waits for the
    // open's own `yt-dlp` to finish (`SessionUrlResolver::open_settled`).
    // A queue brought back from the last start contacts no server before Play.
    let media_active = has_loaded_media_state(state)
        && !state.history.awaiting_play()
        && state.media_load_state == network_media::MediaLoadState::Playing;
    let target = okp_session::queue_prefetch::queue_prefetch_target(
        media_active,
        queue_is_private(state),
        state.playlist.list(),
        current.as_ref(),
        &state.url_resolver,
        state.replay_cache.session_cache(),
    );
    state.url_resolver.prefetch_queue(target.as_deref());
}

/// The viewer is told after this time why the file they chose does not open.
const TELL_OF_DISK: Duration = Duration::from_secs(1);
pub(crate) const WAITING_FOR_DISK_NOTICE: &str = "Waiting for the disk…";

/// What a [`poll_playlist`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlaylistPoll {
    pub(crate) played: bool,
    pub(crate) toast: Option<&'static str>,
}

/// Tests that open a local file and then navigate its folder, or open folders through the
/// chooser path: let the background reads land the way the shell's poll would. Returns the
/// toast the last poll asked for.
#[cfg(test)]
pub(crate) fn settle_playlist(state: &Rc<RefCell<PlayerState>>) -> Option<&'static str> {
    // Only a read that never lands uses this up, see `READ_LIMIT` in the tests below.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut toast = None;
    while state.borrow().playlist.is_reading() && std::time::Instant::now() < deadline {
        toast = poll_playlist(state).toast.or(toast);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    poll_playlist(state).toast.or(toast)
}

/// Run `open` for an entry of the queue in front: what the viewer picked in it goes on.
pub(crate) fn in_queue<T>(state: &Rc<RefCell<PlayerState>>, open: impl FnOnce() -> T) -> T {
    let before = std::mem::replace(&mut state.borrow_mut().queue_step, true);
    let result = open();
    state.borrow_mut().queue_step = before;
    result
}

/// Carry out an open the session playlist planned: load its item the way the shell loads any
/// source, then tell the playlist how it went so that the cursor moves only when it loaded.
pub(crate) fn play_planned(state: &Rc<RefCell<PlayerState>>, open: PlannedOpen) -> bool {
    let new_media = open.opens_new_queue();
    // A plain web address is opened again as any other row (#1760).
    let replays = open.replays_current() && !is_plain_address(open.item());
    let source_before = state.borrow().source_generation;
    // What waits in the player's own pause gives way. After the viewer's step the pause ends, and what
    // follows by itself goes on waiting in it.
    let held = {
        let state = state.borrow();
        !state.lane_opening && state.history.is_held()
    };
    let automatic = open.is_automatic();
    let across_private = new_media && state.borrow_mut().playlist.take_open_across_private();
    // Now, and not after the load: that can put another queue in front.
    let private_queue = !new_media && state.borrow().playlist.is_private();
    // A private session begins every film anew, as its library does.
    let goes_on = open
        .resume_from()
        .filter(|_| !replays && !private_queue && !state.borrow().private_session);
    if goes_on.is_some() {
        state.borrow_mut().lane_start = goes_on;
    }
    let loaded = if replays {
        restart_current_file(state)
    } else {
        // An automatic advance does not save the previous item's progress as a user choice:
        // EOF already finished it.
        let private = {
            let state = state.borrow();
            if new_media || state.lane_opening {
                state.private_session || across_private || state.opening_from_private
            } else {
                queue_is_private(&state)
            }
        };
        // It ends what a private session left on the file, unless it is a queue of one, or a lane
        // that comes back.
        let intent = if !open.is_automatic() {
            okp_core::history::HistoryOpenIntent::Explicit
        } else if private || new_media || state.borrow().lane_opening {
            okp_core::history::HistoryOpenIntent::Automatic
        } else {
            okp_core::history::HistoryOpenIntent::QueueAdvance
        };
        // A row can name the time it starts at, and its open does not: the list does not tell.
        let load = || load_chosen_item(state, open.item().clone(), intent, private);
        if new_media {
            load()
        } else {
            in_queue(state, load)
        }
    };
    let subtitles = open.subtitles().to_vec();
    {
        let mut state = state.borrow_mut();
        if goes_on.is_some() {
            state.lane_start = None; // also when it was not loaded
        }
        // Of a page elsewhere only a step tells: a queue that did not open leaves the one before it.
        let step_failed = !new_media
            && !state.lane_opening
            && state.source_generation != source_before
            && crate::queue_resume::failed_in_front(&state, open.item());
        let outcome = if loaded {
            OpenOutcome::Opened
        } else if step_failed || crate::queue_resume::video_failed(&state, open.item()) {
            // Its card is in front, so it is the current row for Retry and the next start.
            OpenOutcome::Failed
        } else {
            OpenOutcome::Refused
        };
        state.playlist.opened(open, outcome);
        if new_media && outcome != OpenOutcome::Refused {
            let private = state.private_session || across_private;
            state.playlist.new_queue_opened(private);
        }
        // A lane that comes back is what it was before: see `music_lane::swap_lanes`. So is a file
        // that repeats.
        if !state.lane_opening && !replays {
            if outcome != OpenOutcome::Refused {
                if private_queue || state.playlist.is_private() {
                    chosen_in_private(&mut state);
                }
            } else if (private_queue || state.playlist.is_private() || across_private)
                && state.source_generation != source_before
            {
                // Its failure card names it, and its queue may still be the one before.
                let source = state.source_generation;
                state.remote.keep_unnamed(source);
            }
        }
        let state = &mut *state;
        forget_replay_on_reach_outside(&mut state.replay_on_reach, state.playlist.list().items());
    }
    // Unless it could not be asked for at all: the engine still has the row that waits.
    if held && !(automatic && loaded) && state.borrow().source_generation != source_before {
        play_chosen_media(state);
    } else if held && loaded {
        state.borrow_mut().history.holds_for_play();
    }
    if loaded && !subtitles.is_empty() {
        load_selected_subtitles(state, subtitles);
    }
    if new_media {
        present_new_media(state);
    }
    // A lane that comes back goes on where it was.
    if loaded && !state.borrow().lane_opening {
        item_begins(state);
        keep_private_place(state);
    }
    loaded
}

/// What is open now was chosen in a private session, which may be over: a folder that was still
/// being read, or what follows in a queue of that session. History, the next start and a paired
/// phone learn nothing of it, as if it had opened during the session. Opened anew, it is public.
pub(crate) fn chosen_in_private(state: &mut PlayerState) {
    state.playlist.keep_private();
    // As it was loaded: a row can name a start time, which its key in History does not have.
    if let Some(source) = current_history_source(state) {
        state.history.suppress_private(&source);
    }
    state.remote.keep_unnamed(state.source_generation);
}

/// Run `open` for something that a private session chose and that opens only now, after it. It is
/// looked up without the viewer's sign-in, and told to nobody.
pub(crate) fn open_from_private<T>(
    state: &Rc<RefCell<PlayerState>>,
    open: impl FnOnce() -> T,
) -> T {
    let before = {
        let mut state = state.borrow_mut();
        state.opening_from_private = true;
        state.source_generation
    };
    let result = open();
    let mut state = state.borrow_mut();
    state.opening_from_private = false;
    if state.source_generation != before
        && let Some(source) = current_history_source(&state)
    {
        if crate::queue_resume::current_row(&state, &source).is_some() {
            chosen_in_private(&mut state);
        } else {
            // It was refused, and the queue is still the one before.
            state.history.suppress_private(&source);
            let source = state.source_generation;
            state.remote.keep_unnamed(source);
        }
    }
    result
}

/// Retry on the failure card. The viewer repeats what they chose: what a private session chose is
/// still private.
pub(crate) fn retry_failed_media(state: &Rc<RefCell<PlayerState>>) {
    let (source, private) = {
        let state = state.borrow();
        let private = state.remote.is_unnamed(state.source_generation);
        (state.retry_load_source.clone(), private)
    };
    let refused = matches!(&source, Some(network_media::LoadFailureSource::Url(url))
        if crate::queue_resume::refused_at_once(&state.borrow(), url));
    if !refused {
        choose(state);
    }
    let open = || match source {
        Some(network_media::LoadFailureSource::Url(url)) => {
            if !crate::queue_resume::retry(state, &url)
                && !retry_row(state, &PlaylistItem::Url(url.clone()))
            {
                load_media_url(state, url);
            }
        }
        Some(network_media::LoadFailureSource::Local(path))
            if !retry_row(state, &PlaylistItem::Local(path.clone())) =>
        {
            load_media_path(state, path);
        }
        _ => {}
    };
    if private {
        open_from_private(state, open);
    } else {
        open();
    }
}

/// Retry of the current row of Up Next opens it again, and the others stay. False when what failed is
/// not that row, or is there alone: then it opens as anew, but a song of an album stays music.
fn retry_row(state: &Rc<RefCell<PlayerState>>, failed: &PlaylistItem) -> bool {
    let (open, place) = {
        let mut state = state.borrow_mut();
        state.history.save_progress(); // the viewer can have moved since the last one
        let state = &*state;
        let list = state.playlist.list();
        let music = state.lanes.active() == okp_core::media_lanes::MediaLane::Music;
        let keeps = list.len() > 1 || music && state.lanes.is_loaded();
        let row = crate::queue_resume::current_row(state, failed).filter(|_| keeps);
        let index = row.as_ref().and_then(|_| list.current_index());
        let place = row
            .filter(|_| !state.private_session && !state.opening_from_private)
            .map_or(0.0, |row| {
                crate::queue_resume::place_in_history(state, &row)
            });
        (index.and_then(|index| state.playlist.jump(index)), place)
    };
    let Some(open) = open else { return false };
    {
        let mut state = state.borrow_mut();
        // It goes on where it broke off, and not at the time that its address names.
        state.next_launch_directives = (place > 0.0).then(|| LaunchDirectives {
            resume_seconds: Some(place),
            ..LaunchDirectives::default()
        });
        // It is as private as it was, whatever its queue is: see `retry_failed_media`.
        state.lane_opening = true;
    }
    let loaded = play_planned(state, open);
    {
        let mut state = state.borrow_mut();
        state.next_launch_directives = None;
        state.lane_opening = false;
    }
    if loaded {
        play_chosen_media(state);
        if let PlaylistItem::Url(url) = failed {
            arm_replay_cache_candidate(state, okp_core::url_start::url_identity(url));
        }
    }
    bring_player_forward_at_next_poll(state);
    true
}

/// What the player has paused by itself, because it waits for Play, did not open. The pause ends
/// with it: the viewer has paused nothing, and what they choose next plays.
fn end_hold(state: &mut PlayerState) {
    if !state.history.is_held() {
        return;
    }
    state.history.release_hold();
    if let Some(mpv) = state.mpv.as_ref()
        && let Err(error) = mpv.set_paused(false)
    {
        eprintln!("Could not end the pause: {error}");
    }
}

/// Whether what plays is kept from the desktop, which shows it on the lock screen too: the private
/// session is on, or its queue plays on after it.
///
/// A film from before the session that comes back from under a song is none of these, although
/// what follows in its queue is private.
pub(crate) fn names_nothing(state: &PlayerState) -> bool {
    state.private_session
        || state.remote.is_unnamed(state.source_generation)
        || state.playlist.is_private()
            && current_history_source(state)
                .is_none_or(|source| state.history.is_source_suppressed(&source))
}

/// The library keeps places of its own, and to it this film has just begun. One in the queue of a
/// private session has none, also when the session ends before it is on screen.
pub(crate) fn keep_private_place(state: &Rc<RefCell<PlayerState>>) {
    let state = state.borrow();
    if (state.playlist.is_private() || state.opening_from_private)
        && let Some(url) = &state.current_url
    {
        okp_core::jellyfin::film_in_private(url, 0.0, true);
    }
}

/// This item of Up Next begins, chosen or in its turn, at its place in the history.
pub(crate) fn item_begins(state: &Rc<RefCell<PlayerState>>) {
    let (library, url) = {
        let state = state.borrow();
        (state.library.upgrade(), state.current_url.clone())
    };
    if let (Some(library), Some(url)) = (library, url) {
        library.item_begins(&url);
    }
}

/// Load a local file the playlist chose; Up Next is the playlist's to update.
fn load_media_path_source(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
) -> bool {
    if !is_media_path(&path) {
        return false;
    }
    let source = PlaylistItem::Local(path.clone());
    let start = prepare_history_open_at(state, &source, None, private);
    let lane_start = state.borrow_mut().lane_start.take();

    let result = {
        let state = state.borrow();
        load_new_source(&state, |mpv| match (lane_start, path.to_str()) {
            (Some(seconds), Some(target)) => {
                mpv.load_with_file_options(target, &[("start", format!("{seconds:.3}"))])
            }
            _ => mpv.load_file_async(&path),
        })
    };

    match result {
        Some(Err(error)) => {
            history_open_refused(state, source);
            eprintln!("Failed to load media '{}': {error}", path.display());
            set_local_load_failure(state, path, format!("libmpv error {error}"));
            false
        }
        Some(Ok(entry)) => {
            remember_opened_media_source(state, path, start, intent, private);
            state.borrow_mut().current_engine_entry = entry;
            true
        }
        None => {
            remember_opened_media_source(state, path, start, intent, private);
            true
        }
    }
}

/// What History is told of an open. Something of a private session releases nothing there: what
/// the viewer removed stays removed after the session.
fn history_intent(
    state: &PlayerState,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
) -> okp_core::history::HistoryOpenIntent {
    if private || state.opening_from_private {
        okp_core::history::HistoryOpenIntent::Automatic
    } else {
        intent
    }
}

/// A user's choice reopens a source History hid; an automatic advance does not.
pub(crate) fn open_intent(chosen: bool) -> okp_core::history::HistoryOpenIntent {
    if chosen {
        okp_core::history::HistoryOpenIntent::Explicit
    } else {
        okp_core::history::HistoryOpenIntent::Automatic
    }
}

/// Make a local file the open source: what plays, what History restores, what Retry reloads.
/// Up Next is the session playlist's. The file was opened without asking the history first
/// (tests); [`remember_opened_media_source`] is the open path's.
#[cfg(test)]
pub(crate) fn remember_loaded_media_source(state: &Rc<RefCell<PlayerState>>, path: PathBuf) {
    let start = prepare_history_open(state, &PlaylistItem::Local(path.clone()));
    remember_opened_media_source(
        state,
        path,
        start,
        okp_core::history::HistoryOpenIntent::Explicit,
        false,
    );
}

/// Make a local file the engine took the open source. `remembered_resume` is where the
/// session history said it starts ([`prepare_history_open`]); its remembered choices come
/// back from the history once it has loaded.
fn remember_opened_media_source(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    remembered_resume: Option<f64>,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
) {
    let retry_source = network_media::LoadFailureSource::local(path.clone());
    let nfo_path = path.clone();
    let mut state = state.borrow_mut();
    let source = PlaylistItem::Local(path.clone());
    crate::file_choices::opens(&mut state, &source, intent, private);
    advance_source_generation(&mut state, Some(&source), None);
    replaces_saved_queue(&mut state, private);
    let told = history_intent(&state, intent, private);
    state
        .history
        .dispatched(PlaylistItem::Local(path.clone()), true, told);
    let directives = state.next_launch_directives.take().unwrap_or_default();
    reset_video_transform_for_new_media(&mut state);
    state.ab_loop = AbLoopState::default();
    state.karaoke.begin_source();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.set_media_source(Some(path.clone()));
    }
    state.current_file = Some(path);
    state.current_url = None;
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::Pending;
    state
        .nfo_title_jobs
        .resolve(state.source_generation, nfo_path);
    state.thumbnail_request_key = None;
    state.pending_subtitles.clear();
    state.pending_resume =
        launch_args::resolve_resume(directives.resume_seconds, remembered_resume).map(|target| {
            PendingResume {
                source_generation: state.source_generation,
                target,
            }
        });
    state.pending_launch_tracks = directives.has_tracks().then_some(PendingLaunchTracks {
        source_generation: state.source_generation,
        subtitle: directives.subtitle,
        audio: directives.audio,
    });
    state.pending_preferences = None;
    // A local file is also loading until `FileLoaded` fires (near-instant on a local
    // disk, but the surface is shared with network sources for consistency).
    state.media_load_state = network_media::MediaLoadState::Loading;
    state.retry_load_source = Some(retry_source);
    state.last_load_diagnostic = None;
}

/// Remember a fresh URL open the history was not asked about first (tests): it plays alone in
/// Up Next.
#[cfg(test)]
pub(crate) fn remember_loaded_url(state: &Rc<RefCell<PlayerState>>, url: String) {
    remember_loaded_url_source(state, url.clone());
    follow_open(state, PlaylistItem::Url(url));
}

/// Remember a URL open the history was asked about first: it plays alone in Up Next.
fn remember_opened_url(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    remembered_resume: Option<f64>,
    url_start: Option<f64>,
    intent: okp_core::history::HistoryOpenIntent,
) {
    remember_opened_url_source(
        state,
        url.clone(),
        remembered_resume,
        url_start,
        intent,
        false,
    );
    follow_open(state, PlaylistItem::Url(url));
}

/// Load a URL the playlist chose; Up Next is the playlist's to update.
fn load_media_url_source(
    state: &Rc<RefCell<PlayerState>>,
    split: &UrlStart,
    intent: okp_core::history::HistoryOpenIntent,
    playlist_request_id: Option<u64>,
    private: bool,
) -> bool {
    let url = &split.url;
    if !is_playable_playlist_url(url) || crate::queue_resume::opens_later(state, url) {
        return false;
    }
    let source = PlaylistItem::Url(url.clone());
    let start = prepare_history_open_at(state, &source, split.start, private);
    let lane_start = state.borrow_mut().lane_start.take();
    if okp_core::jellyfin::is_direct_play(url)
        && okp_core::jellyfin::direct_play_title(url).is_none()
        && !okp_core::jellyfin::is_unavailable_playlist_stream(url)
        && !okp_core::jellyfin::is_saved_playlist_stream(url)
        && !okp_core::jellyfin::opens_again(url)
    {
        history_open_refused(state, source);
        set_load_failure(
            state,
            url.clone(),
            "Open this video again from the Jellyfin library.".to_owned(),
        );
        return false;
    }
    let (has_engine, resolves) = {
        let state = state.borrow();
        let has_engine = state.mpv.is_some();
        // A fresh profile's first own yt-dlp may still be installing: the
        // resolver then waits for it rather than refusing the page (#1230).
        let resolves =
            has_engine && url_resolver::needs_yt_dlp(url) && state.url_resolver.resolver_expected();
        (has_engine, resolves)
    };

    if resolves {
        remember_resolving_url_source(state, url.clone(), start, split.start, intent, private);
        let mut state = state.borrow_mut();
        if playlist_request_id.is_none()
            && let Some(mpv) = &state.mpv
        {
            // In turn: a film that is still on its way to the engine is to stop too (#1669).
            let _ = mpv.stop();
        }
        let options = configured_raw_mpv_options(&state.settings);
        state.url_resolver.set_mpv_options(options);
        look_up_in_private(&mut state, private);
        let request_id = playlist_request_id.unwrap_or(state.source_generation);
        state
            .url_resolver
            .start_when_ready(url.clone(), None, request_id);
        return true;
    }

    if has_engine && url_resolver::requires_yt_dlp(url) {
        remember_opened_url_source(state, url.clone(), start, split.start, intent, private);
        if let Some(mpv) = state.borrow().mpv.as_ref() {
            let _ = mpv.stop();
        }
        if let Some(line) = okp_session::url_resolve::extractor_failure_log_line(
            "Open URL",
            &UrlResolveError::ToolMissing,
        ) {
            eprintln!("{line}");
        }
        fail_url_resolution(
            state,
            url.clone(),
            url_resolver::diagnose_resolve_error(&UrlResolveError::ToolMissing),
        );
        return false;
    }

    let result = {
        let mut state = state.borrow_mut();
        state.choices.loads(url);
        load_new_url_source(&state, url, lane_start)
    };
    let entry = match result {
        Some(Err(error)) => {
            history_open_refused(state, source);
            eprintln!("Failed to load URL '{url}': {error}");
            set_load_failure(state, url.clone(), format!("libmpv error {error}"));
            return false;
        }
        Some(Ok(entry)) => entry,
        None => None,
    };
    remember_opened_url_source(state, url.clone(), start, split.start, intent, private);
    state.borrow_mut().current_engine_entry = entry;
    true
}

/// Replace only the page at the cursor. Opening the track via Open URL
/// again would reset Up Next and discard the rest of the playlist.
fn open_playlist_track(state: &Rc<RefCell<PlayerState>>, item: PlaylistItem, request_id: u64) {
    let PlaylistItem::Url(url) = item else { return };
    let (subtitles, tracks, start) = {
        let mut player = state.borrow_mut();
        let start = player
            .pending_resume
            .filter(|resume| resume.target.origin == launch_args::ResumeOrigin::ExplicitLaunch)
            .map(|resume| resume.target.seconds);
        (
            std::mem::take(&mut player.pending_subtitles),
            player.pending_launch_tracks.take(),
            start,
        )
    };
    let split = UrlStart { url, start };
    let private = queue_is_private(&state.borrow());
    let intent = state.borrow().history.current_intent();
    let waits = state.borrow().history.awaiting_play();
    let held = state.borrow().history.is_held();
    let loaded = in_queue(state, || {
        load_media_url_source(state, &split, intent, Some(request_id), private)
    });
    let mut player = state.borrow_mut();
    if player.playlist.is_private() {
        chosen_in_private(&mut player); // only the page was, so far
    }
    if loaded {
        if waits {
            player.history.restored_item_loads(); // as the page did
        }
        if held {
            player.history.holds_for_play();
        }
        player.pending_subtitles = subtitles;
        player.pending_launch_tracks = tracks.map(|tracks| PendingLaunchTracks {
            source_generation: player.source_generation,
            ..tracks
        });
    }
}

fn persist_rotated_cookies_file(path: &Path, rotated: &[okp_core::youtube_access::WebCookie]) {
    if rotated.is_empty()
        || !path.is_file()
        || !crate::youtube_signin::is_managed_cookies_file(path)
    {
        return;
    }
    let Ok(existing_raw) = std::fs::read_to_string(path) else {
        return;
    };
    let mut merged = okp_core::youtube_access::parse_netscape_cookie_text(&existing_raw);
    for cookie in rotated {
        if let Some(slot) = merged.iter_mut().find(|existing| {
            existing.domain.eq_ignore_ascii_case(&cookie.domain)
                && existing.path == cookie.path
                && existing.name == cookie.name
        }) {
            *slot = cookie.clone();
        } else {
            merged.push(cookie.clone());
        }
    }
    let text = okp_core::youtube_access::netscape_cookie_text(&merged);
    let Some(parent) = path.parent() else {
        return;
    };
    let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent) else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600));
    }
    if std::io::Write::write_all(&mut tmp, text.as_bytes()).is_ok() {
        let _ = tmp.persist(path);
    }
}

pub(crate) fn poll_url_resolution(state: &Rc<RefCell<PlayerState>>) -> Option<String> {
    let (completion, playlist, rotated_cookies_target) = {
        let mut player = state.borrow_mut();
        if let Some(url) = player.url_resolver.take_refused() {
            reopen_url_for_retry(&mut player, url);
        }
        let completion = player.url_resolver.poll();
        let playlist = player.url_resolver.take_playlist();
        let mut rotated = Vec::new();
        for event in player.url_resolver.take_access_events() {
            if let okp_session::youtube_access::YoutubeAccessEvent::CookiesRotated { cookies } =
                event
            {
                rotated.extend(cookies);
            }
        }
        let rotated_cookies_target = (!rotated.is_empty()
            && !player.private_session
            && player.settings.youtube_cookies_source()
                == okp_core::settings::YoutubeCookiesSource::File)
            .then(|| {
                player
                    .settings
                    .youtube_cookies_file()
                    .map(|path| (path, rotated))
            })
            .flatten();
        (completion, playlist, rotated_cookies_target)
    };
    if let Some((path, rotated)) = rotated_cookies_target {
        persist_rotated_cookies_file(&path, &rotated);
    }
    if let Some(outcome) = playlist {
        let page = state.borrow().current_url.clone()?;
        let request_id = state.borrow().source_generation;
        let mut notice = None;
        let first = outcome.and_then(|playlist| {
            if playlist.truncated {
                notice = Some(format!(
                    "Only the first {} playlist entries were read.",
                    youtube_playlist::MAX_ENTRIES
                ));
            }
            state
                .borrow_mut()
                .playlist
                .expand_playlist(playlist.entries, request_id)
                .ok_or_else(|| UrlResolveError::Failed {
                    detail: "Could not add the YouTube playlist to the queue.".to_owned(),
                })
        });
        match first {
            Ok(item) => open_playlist_track(state, item, request_id),
            Err(error) => fail_url_resolution(state, page, youtube_playlist::diagnose(&error)),
        }
        return notice;
    }
    let Some(mut completion) = completion else {
        apply_guest_metadata(state);
        apply_signed_metadata(&mut state.borrow_mut());
        return None;
    };
    let recovering = {
        let mut player = state.borrow_mut();
        let player = &mut *player;
        player
            .resolved_playback
            .prepare_retry(&mut player.url_resolver, &mut completion);
        player.resolved_playback.recovering()
    };
    if !recovering
        && matches!(
            completion.outcome,
            Err(UrlResolveError::NotPlayableMedia { .. })
        )
    {
        let next = state
            .borrow_mut()
            .playlist
            .skip_unavailable_start(completion.request_id);
        if let Some(item) = next {
            open_playlist_track(state, item, completion.request_id);
            return None;
        }
    }
    let url = completion.original_url.clone();
    let av1_notice = crate::av1_choice::resolved(&mut state.borrow_mut(), &mut completion);
    let load = match &completion.outcome {
        Ok(_) => {
            let mut state = state.borrow_mut();
            let mut playback = std::mem::take(&mut state.resolved_playback);
            let mut target = None;
            let result = load_new_source(&state, |mpv| {
                target = playback.load(mpv, &state.url_resolver, &mut completion)?;
                Ok(())
            });
            state.resolved_playback = playback;
            if matches!(result, Some(Ok(()))) {
                state.current_engine_entry = state.resolved_playback.active_entry();
                state.pending_signed_metadata =
                    completion.bind_signed_metadata(signed_metadata_load(&state));
            }
            if matches!(result, Some(Ok(())))
                && let Ok(resolved) = completion.outcome
            {
                state.engine_title_is_display_only = target
                    .as_deref()
                    .is_some_and(|target| resolved.display_only_title(target).is_some());
                state.resolved_engine_url = target;
                state.resolved_url_title = resolved.title;
                state.resolved_youtube = resolved.youtube;
                state.resolved_web_page = resolved.web_page;
                if let Some(storyboard) = resolved.storyboard {
                    state.storyboard = Some(storyboard);
                    state.storyboard_fetch_started = false;
                }
                if resolved.storyboard_timeline.is_some() {
                    state.storyboard_timeline = resolved.storyboard_timeline;
                }
                let private = state.private_session;
                store_thumbnail(&mut state, &url, resolved.thumbnail_url.as_deref(), private);
            }
            result
        }
        Err(error) if url_resolver::falls_back_to_direct(error, &url) => {
            let result = load_new_url_source(&state.borrow(), &url, None);
            if let Some(Ok(entry)) = result {
                state.borrow_mut().current_engine_entry = entry;
            }
            result.map(|inner| inner.map(|_| ()))
        }
        Err(error) => {
            let mut diagnostic = url_resolver::diagnose_resolve_error(error);
            if matches!(error, UrlResolveError::SignInRequired { .. })
                && okp_core::youtube_open::is_youtube_url(&url)
                && !state.borrow().private_session
            {
                diagnostic.kind = okp_core::playback_failure::PlaybackFailureKind::SignInRequired;
                let recovery = if state.borrow().url_resolver.is_private() {
                    "It was opened in a private session, which does not use your YouTube sign-in. Open the video again to use it."
                } else if state.borrow().url_resolver.sign_in_left_out() {
                    "Your YouTube sign-in was not used because a private session was on. Retry to use it."
                } else {
                    "Configure browser cookies or a cookies file in Settings → Integration → Online video, then retry."
                };
                if let Some((head, reason)) = diagnostic
                    .message
                    .split_once(&format!("\n{}", url_resolver::EXTRACTOR_REASON_PREFIX))
                {
                    diagnostic.message = format!(
                        "{head} {recovery}\n{}{reason}",
                        url_resolver::EXTRACTOR_REASON_PREFIX
                    );
                } else {
                    diagnostic.message = format!("{} {recovery}", diagnostic.message);
                }
            }
            fail_url_resolution(state, url, diagnostic);
            return None;
        }
    };
    if let Some(Err(error)) = load {
        let recovered = {
            let mut player = state.borrow_mut();
            if player.url_resolver.fall_back_from_guest(&url) {
                player.resolved_engine_url = None;
                player.media_load_state = network_media::MediaLoadState::Loading;
                player.last_load_diagnostic = None;
                true
            } else if player.url_resolver.retry_after_engine_failure(&url) {
                reopen_url_for_retry(&mut player, url.clone());
                true
            } else {
                false
            }
        };
        if !recovered {
            fail_url_resolution(
                state,
                url,
                okp_core::playback_failure::PlaybackFailureDiagnostic::application(format!(
                    "libmpv error {error}"
                )),
            );
        }
    }
    apply_guest_metadata(state);
    apply_signed_metadata(&mut state.borrow_mut());
    av1_notice
}

pub(crate) fn signed_metadata_load(state: &PlayerState) -> SignedMetadataLoad {
    SignedMetadataLoad {
        source_generation: state.source_generation,
        engine_entry: state.current_engine_entry,
        private_switches: state.private_switches,
        private: queue_is_private(state),
    }
}

fn apply_signed_metadata(player: &mut PlayerState) {
    use network_media::MediaLoadState;
    let load = signed_metadata_load(player);
    let readiness = match player.media_load_state {
        MediaLoadState::Loading => SignedMetadataStatus::Opening,
        MediaLoadState::Playing => SignedMetadataStatus::Loaded,
        MediaLoadState::Failed | MediaLoadState::Idle => SignedMetadataStatus::Discard,
    };
    if let Some(mut metadata) =
        SignedOpenMetadata::poll(&mut player.pending_signed_metadata, load, readiness)
        && player.current_url.as_deref() == Some(metadata.original_url.as_str())
    {
        if let Some(title) = &metadata.title {
            player
                .history
                .enrich_current_url_title(&metadata.original_url, title);
            player
                .playlist
                .set_url_title(metadata.original_url.clone(), title.clone());
        }
        if player
            .mpv
            .as_ref()
            .is_some_and(|mpv| !mpv.observed_chapters().is_empty())
        {
            metadata.chapters.clear();
        }
        if player.storyboard.is_some() {
            metadata.storyboard = None;
        }
        apply_url_metadata(player, *metadata);
    }
}

fn apply_guest_metadata(state: &Rc<RefCell<PlayerState>>) {
    let mut player = state.borrow_mut();
    if let Some(metadata) = player.url_resolver.take_guest_metadata() {
        apply_url_metadata(&mut player, metadata);
    }
}

fn apply_url_metadata(
    player: &mut PlayerState,
    metadata: okp_core::url_resolver::ResolvedUrlStream,
) {
    if player.current_url.as_deref() != Some(metadata.original_url.as_str()) {
        return;
    }
    if !metadata.chapters.is_empty()
        && let Some(mpv) = player.mpv.as_ref()
    {
        let chapters: Vec<_> = metadata
            .chapters
            .iter()
            .map(|chapter| (chapter.start, chapter.title.as_deref()))
            .collect();
        let _ = mpv.set_chapters(&chapters);
    }
    if let Some(title) = metadata.title {
        player.resolved_url_title = Some(title);
    }
    if let Some(full) = metadata.youtube {
        if let Some(current) = &mut player.resolved_youtube {
            current.update_details(full);
        } else {
            player.resolved_youtube = Some(full);
        }
    }
    if let Some(storyboard) = metadata.storyboard {
        if let Some(cancel) = player.storyboard_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        player.storyboard = Some(storyboard);
        player.storyboard_fetch_started = false;
    }
    if metadata.storyboard_timeline.is_some() {
        player.storyboard_timeline = metadata.storyboard_timeline;
    }
    let private = player.private_session;
    let (url, thumbnail) = (&metadata.original_url, metadata.thumbnail_url.as_deref());
    store_thumbnail(player, url, thumbnail, private);
}

fn fail_url_resolution(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    diagnostic: okp_core::playback_failure::PlaybackFailureDiagnostic,
) {
    end_hold(&mut state.borrow_mut());
    history_open_refused(state, PlaylistItem::Url(url.clone()));
    let mut state = state.borrow_mut();
    state.pending_resume = None;
    state.pending_launch_tracks = None;
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(network_media::LoadFailureSource::url(url));
    state.last_load_diagnostic = Some(diagnostic);
}

fn load_new_source<T>(
    state: &PlayerState,
    load: impl FnOnce(&Mpv) -> Result<T, okp_mpv::MpvError>,
) -> Option<Result<T, okp_mpv::MpvError>> {
    let mpv = state.mpv.as_ref()?;
    crate::load_steps::log_load_step("loadfile-begin");
    let result =
        load_new_source_with_global_subtitle_scale(mpv, state.settings.subtitle_scale(), load);
    if result.is_ok() {
        crate::load_steps::log_load_step("loadfile-sent");
    }
    Some(result)
}

pub(crate) fn url_load_file_options(
    url: &str,
    lane_start: Option<f64>,
) -> Vec<(&'static str, String)> {
    let mut options = vec![("ytdl", "no".to_owned())];
    if let Some(seconds) = lane_start.filter(|s| s.is_finite() && *s > 0.0) {
        options.push(("start", format!("{seconds:.3}")));
    }
    if okp_core::jellyfin::is_direct_play(url) {
        if let Some(title) = okp_core::jellyfin::direct_play_title(url) {
            options.push(("force-media-title", title));
        }
        // Stream directly without spooling to disk so range seeks stay nimble.
        options.extend([
            ("cache", "yes".to_owned()),
            ("cache-secs", "20".to_owned()),
            ("demuxer-max-bytes", "134217728".to_owned()),
            ("demuxer-max-back-bytes", "67108864".to_owned()),
            ("cache-pause-initial", "no".to_owned()),
            ("cache-on-disk", "no".to_owned()),
        ]);
        options.extend(okp_core::jellyfin::load_options(url, lane_start));
    }
    options
}

fn load_new_url_source(
    state: &PlayerState,
    url: &str,
    lane_start: Option<f64>,
) -> Option<Result<Option<i64>, okp_mpv::MpvError>> {
    let mut options = url_load_file_options(url, lane_start);
    let plain = okp_session::repeat_round::is_plain_address(&PlaylistItem::Url(url.to_owned()));
    if let Some(mpv) = state.mpv.as_ref().filter(|_| plain) {
        options.extend(mpv.held_end(url));
    }
    load_new_source(state, |mpv| mpv.load_with_file_options(url, &options))
}

pub(crate) fn configured_url_load_options(
    settings: &settings::SettingsStore,
    url: &str,
) -> network_media::UrlLoadOptions {
    let configured_options = configured_raw_mpv_options(settings);
    network_media::url_load_options(
        url,
        configured_options
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    )
}

pub(crate) fn load_new_source_with_global_subtitle_scale<T>(
    mpv: &Mpv,
    global_scale: f64,
    load: impl FnOnce(&Mpv) -> Result<T, okp_mpv::MpvError>,
) -> Result<T, okp_mpv::MpvError> {
    if let Err(error) = mpv.set_subtitle_scale_async(global_scale) {
        eprintln!("Failed to reset subtitle size for new media: {error}");
    }
    load(mpv)
}

/// Make a URL the open source. Up Next is the session playlist's. The URL was opened without
/// asking the history first (tests); [`remember_opened_url_source`] is the open path's.
#[cfg(test)]
pub(crate) fn remember_loaded_url_source(state: &Rc<RefCell<PlayerState>>, url: String) {
    let start = prepare_history_open(state, &PlaylistItem::Url(url.clone()));
    remember_opened_url_source(
        state,
        url,
        start,
        None,
        okp_core::history::HistoryOpenIntent::Explicit,
        false,
    );
}

/// Make a URL the engine took the open source; see [`remember_opened_media_source`].
fn remember_opened_url_source(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    remembered_resume: Option<f64>,
    url_start: Option<f64>,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
) {
    remember_url_source(
        state,
        url,
        remembered_resume,
        url_start,
        intent,
        private,
        false,
    );
}

/// [`remember_opened_url_source`] for a page the resolver starts on next: the Open URL
/// dialog's prefetch of that page keeps running for the start to adopt (#1340).
fn remember_resolving_url_source(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    remembered_resume: Option<f64>,
    url_start: Option<f64>,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
) {
    remember_url_source(
        state,
        url,
        remembered_resume,
        url_start,
        intent,
        private,
        true,
    );
}

fn remember_url_source(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    remembered_resume: Option<f64>,
    url_start: Option<f64>,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
    resolves: bool,
) {
    let mut state = state.borrow_mut();
    let source = PlaylistItem::Url(url.clone());
    crate::file_choices::opens(&mut state, &source, intent, private);
    advance_source_generation(&mut state, Some(&source), resolves.then_some(url.as_str()));
    replaces_saved_queue(&mut state, private);
    let told = history_intent(&state, intent, private);
    state
        .history
        .dispatched(PlaylistItem::Url(url.clone()), true, told);
    let directives = state.next_launch_directives.take().unwrap_or_default();
    reset_video_transform_for_new_media(&mut state);
    state.ab_loop = AbLoopState::default();
    state.karaoke.begin_source();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.set_media_source(None);
    }
    state.current_file = None;
    state.current_url = Some(url);
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::NotApplicable;
    state.thumbnail_request_key = None;
    state.chapters_snapshot.clear();
    state.pending_subtitles.clear();
    state.pending_resume =
        launch_args::resolve_resume(directives.resume_seconds.or(url_start), remembered_resume)
            .map(|target| PendingResume {
                source_generation: state.source_generation,
                target,
            });
    // It is known from here on, also when the page never loads.
    if let Some(row) = current_history_source(&state).filter(crate::queue_resume::is_video) {
        let place = state
            .pending_resume
            .map_or(0.0, |resume| resume.target.seconds);
        state.queue_resume.opens(row, place);
    }
    state.pending_launch_tracks = directives.has_tracks().then_some(PendingLaunchTracks {
        source_generation: state.source_generation,
        subtitle: directives.subtitle,
        audio: directives.audio,
    });
    state.pending_preferences = None;
    // A network source is now handed to the engine — show the loading surface until
    // the `FileLoaded` lifecycle event fires (or a failure is reported).
    state.media_load_state = network_media::MediaLoadState::Loading;
    state.retry_load_source = state
        .current_url
        .clone()
        .map(network_media::LoadFailureSource::url);
    state.last_load_diagnostic = None;
}

/// The viewer chooses something now: the file chooser, a drop, Open URL, History, Home, the
/// library, Up Next, Next and Previous, Retry, a return to what is set aside. What was asked for
/// earlier and is not there yet does not open any more, and a file or a folder that is still being
/// read is let go. The files beside the one that plays are still listed. What the queue does by
/// itself is no choice.
///
/// Returns the number for what is there only later: it opens within [`opens_late`], while that is
/// [`is_last_choice`]. Within that this is no new choice, and within [`opens_as`] it is the one that
/// is carried out.
pub(crate) fn choose(state: &Rc<RefCell<PlayerState>>) -> Choice {
    let mut state = state.borrow_mut();
    let before = state.last_choice.last();
    let choice = chooses_a_read(&mut state);
    if choice != before {
        state.playlist.stop_opening();
    }
    choice
}

/// [`choose`], for a file or a folder that the playlist reads first. The playlist itself lets go of
/// the read before it, or keeps that one when it is asked for the same again: a thread that hangs on
/// a silent disk cannot be stopped.
pub(crate) fn chooses_a_read(state: &mut PlayerState) -> Choice {
    let Some(carried_out) = state.carries_out else {
        return state.last_choice.make();
    };
    state.last_choice.counts(carried_out);
    state.last_choice.last()
}

/// A link that arrived with this number is accepted, and opens something. Returns whether nothing
/// was chosen since.
pub(crate) fn counts_as_choice(state: &Rc<RefCell<PlayerState>>, choice: Choice) -> bool {
    let mut state = state.borrow_mut();
    let last = state.last_choice.counts(choice);
    if last {
        state.playlist.stop_opening();
    }
    last
}

pub(crate) fn is_last_choice(state: &Rc<RefCell<PlayerState>>, choice: Choice) -> bool {
    state.borrow().last_choice.is_last(choice)
}

/// Run `open` for what was chosen earlier and is there only now: it is no choice of this moment.
pub(crate) fn opens_late<T>(state: &Rc<RefCell<PlayerState>>, open: impl FnOnce() -> T) -> T {
    let choice = {
        let state = state.borrow();
        state.carries_out.unwrap_or(state.last_choice.last())
    };
    opens_as(state, choice, open)
}

/// Run `open` for what arrived with the number `choice`. That becomes a choice once something
/// opens, and changes nothing when nothing does.
pub(crate) fn opens_as<T>(
    state: &Rc<RefCell<PlayerState>>,
    choice: Choice,
    open: impl FnOnce() -> T,
) -> T {
    let before = state.borrow_mut().carries_out.replace(choice);
    let result = open();
    state.borrow_mut().carries_out = before;
    result
}

/// [`opens_late`], for what a private session may have chosen that is `over` by now. That is still of
/// the session, so the saved queue that nobody has seen stays.
pub(crate) fn opens_late_after<T>(
    state: &Rc<RefCell<PlayerState>>,
    over: bool,
    open: impl FnOnce() -> T,
) -> T {
    if !over {
        return opens_late(state, open);
    }
    crate::queue_resume::opens_late_from_private(&mut state.borrow_mut());
    opens_late(state, || open_from_private(state, open))
}

/// A URL stays marked to arm the replay cache when reached only while it is still in Up Next.
fn forget_replay_on_reach_outside(marked: &mut HashSet<String>, playlist: &[PlaylistItem]) {
    if !marked.is_empty() {
        marked.retain(|url| {
            playlist
                .iter()
                .any(|item| matches!(item, PlaylistItem::Url(queued) if queued == url))
        });
    }
}

pub(crate) fn arm_replay_cache_candidate(state: &Rc<RefCell<PlayerState>>, url: String) {
    let mut state = state.borrow_mut();
    let generation = state.source_generation;
    let enabled =
        state.settings.replay_cache_enabled() && !crate::av1_choice::is_chosen(&state, &url);
    let format_selector = configured_url_load_options(&state.settings, &url)
        .ytdl_format()
        .map(str::to_owned);
    // Nothing of a private queue is left on the disk.
    let private_session = names_nothing(&state) || state.opening_from_private;
    state
        .replay_cache
        .offer_stream(url, generation, enabled, private_session, format_selector);
}

/// Load an item the playlist chose. `save_previous` marks a user's choice; an automatic advance
/// passes false.
pub(crate) fn load_playlist_item(
    state: &Rc<RefCell<PlayerState>>,
    item: PlaylistItem,
    save_previous: bool,
) -> bool {
    let private = {
        let state = state.borrow();
        names_nothing(&state) || state.opening_from_private
    };
    load_chosen_item(state, item, open_intent(save_previous), private)
}

/// `private`: it is looked up without the viewer's sign-in. The queue it opens is not there yet.
pub(crate) fn load_chosen_item(
    state: &Rc<RefCell<PlayerState>>,
    item: PlaylistItem,
    intent: okp_core::history::HistoryOpenIntent,
    private: bool,
) -> bool {
    // An explicit open is a user-driven selection (see below), or a launch the queue applies,
    // which `choose` does not count.
    let playable = match &item {
        PlaylistItem::Local(path) => is_media_path(path),
        PlaylistItem::Url(url) => is_playable_playlist_url(url),
    };
    let refused = matches!(&item, PlaylistItem::Url(url)
        if crate::queue_resume::refused_at_once(&state.borrow(), url));
    if intent == okp_core::history::HistoryOpenIntent::Explicit && playable && !refused {
        choose(state);
    }
    let loaded = match item {
        PlaylistItem::Local(path) => load_media_path_source(state, path, intent, private),
        PlaylistItem::Url(url) => {
            let mut split = split_start_time(&url);
            let page = PlaylistPage::parse(&split.url);
            let arm_replay = page.is_none() && state.borrow().replay_on_reach.contains(&url);
            if let Some(page) = page {
                split.url = page.into_url();
            }
            let loaded = load_media_url_source(state, &split, intent, None, private);
            // A page URL an `ok-player:` link queued arms the replay cache when it is reached,
            // exactly as it would have had the link opened it.
            // Nothing of a private queue is left on the disk.
            if loaded && arm_replay && !state.borrow().playlist.is_private() {
                arm_replay_cache_candidate(state, split.url);
            }
            loaded
        }
    };
    // Only an explicit open releases a per-session History removal guard: repeat and
    // auto-advance never do.
    loaded
}

pub(crate) fn load_m3u_playlist(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    status_toast: Rc<StatusToast>,
) -> bool {
    if !is_playlist_path(&path) {
        status_toast.show("Choose an M3U playlist");
        return false;
    }
    read_m3u_for_open(state, path, None, Vec::new(), Some(status_toast))
}

/// A possible replacement resolves independently. A missing or empty playlist
/// must leave the visible queue and even an earlier folder read alone.
#[derive(Default)]
pub(crate) struct M3uOpening {
    reader: SessionPlaylist,
    pending: Option<M3uOpen>,
    /// Keep one preceding read until the replacement proves playable.
    previous: Option<(SessionPlaylist, M3uOpen)>,
}

struct M3uOpen {
    choice: Choice,
    in_delivery: bool,
    private: bool,
    private_switches: u64,
    directives: Option<LaunchDirectives>,
    subtitles: Vec<PathBuf>,
    toast: Option<Rc<StatusToast>>,
}

impl M3uOpening {
    pub(crate) fn choice(&self) -> Option<Choice> {
        self.pending.as_ref().map(|open| open.choice)
    }

    fn cancel(&mut self) {
        self.reader.stop_opening();
        self.pending = None;
        self.previous = None;
    }
}

pub(crate) fn read_m3u_for_open(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    directives: Option<LaunchDirectives>,
    subtitles: Vec<PathBuf>,
    toast: Option<Rc<StatusToast>>,
) -> bool {
    let mut state = state.borrow_mut();
    let choice = state
        .carries_out
        .unwrap_or_else(|| state.last_choice.arrives());
    let pending = M3uOpen {
        choice,
        in_delivery: false,
        private: state.private_session || state.opening_from_private,
        private_switches: state.private_switches,
        directives,
        subtitles,
        toast,
    };
    let opening = &mut state.m3u_opening;
    if opening.choice().is_some_and(|later| later > choice) {
        return false;
    }
    if let Some(mut previous) = opening.pending.take() {
        previous.in_delivery = false;
        let spare = opening
            .previous
            .take()
            .map(|(reader, _)| reader)
            .unwrap_or_default();
        opening.previous = Some((std::mem::replace(&mut opening.reader, spare), previous));
    }
    opening
        .reader
        .open(&[PlaylistItem::Local(path)], Vec::new());
    opening.pending = Some(pending);
    true
}

/// The launch queue must not release a subsequent request until the read has
/// been applied or abandoned. Only this callback may apply a delivered read:
/// the window poll must not race a deadline that has just retired its ticket.
pub(crate) fn wait_for_m3u_launch(
    state: &Rc<RefCell<PlayerState>>,
    delivery: &LaunchDeliveryGate,
    ticket: launch_args::LaunchTicket,
) {
    let choice = state.borrow_mut().m3u_opening.pending.as_mut().map(|open| {
        open.in_delivery = true;
        open.choice
    });
    let state = Rc::downgrade(state);
    let delivery = Rc::clone(delivery);
    glib::timeout_add_local(Duration::from_millis(10), move || {
        let Some(state) = state.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let current = || state.borrow().m3u_opening.choice() == choice;
        if state.borrow().mpv.is_none() {
            if current() {
                state.borrow_mut().m3u_opening.cancel();
            }
        } else if !delivery.borrow().is_in_flight(ticket) {
            // The deadline releases later launches. The window still owns the read.
            if current()
                && let Some(open) = &mut state.borrow_mut().m3u_opening.pending
            {
                open.in_delivery = false;
            }
        } else if current() {
            poll_m3u_open(&state);
            if current() {
                return glib::ControlFlow::Continue;
            }
        }
        finish_launch_request(&delivery, &state, ticket);
        glib::ControlFlow::Break
    });
}

fn poll_m3u_open(state: &Rc<RefCell<PlayerState>>) -> bool {
    let (open, step) = {
        let state = &mut *state.borrow_mut();
        let opening = &mut state.m3u_opening;
        let Some(choice) = opening.choice() else {
            return false;
        };
        if state.last_choice.has_later_than(choice) {
            opening.cancel();
            return false;
        }
        let step = opening.reader.poll_replacement(state.playlist.list()).pop();
        if opening.reader.is_opening() {
            return false;
        }
        let open = opening.pending.take().unwrap();
        if let Some((reader, previous)) = opening.previous.take()
            && !matches!(step, Some(Background::Open(_)))
        {
            opening.reader = reader;
            opening.pending = Some(previous);
        }
        (open, step)
    };
    let mut played = false;
    let message = if let Some(Background::Open(plan)) = step {
        let over = {
            let state = state.borrow();
            (open.private || open.private_switches != state.private_switches)
                && !state.private_session
        };
        state.borrow_mut().next_launch_directives = open.directives;
        played = opens_as(state, open.choice, || {
            opens_late_after(state, over, || play_planned(state, plan))
        });
        state.borrow_mut().next_launch_directives = None;
        if played {
            let count = state.borrow().playlist.list().len();
            format!("Playlist opened: {count} item{}", plural_s(count))
        } else {
            "Could not open playlist media".to_owned()
        }
    } else {
        "Could not read playlist or no playable media".to_owned()
    };
    apply_launch_subtitles(state, &open.subtitles);
    if let Some(toast) = open.toast {
        toast.show(&message);
    }
    played
}

#[cfg(test)]
pub(crate) fn load_m3u_playlist_silent(state: &Rc<RefCell<PlayerState>>, path: &Path) -> bool {
    okp_session::playlist::read_titled_m3u(path).is_ok_and(|playlist| play_saved(state, playlist))
}

#[cfg(test)]
fn play_saved(
    state: &Rc<RefCell<PlayerState>>,
    playlist: okp_session::playlist::SavedPlaylist,
) -> bool {
    let open = state.borrow().playlist.open_saved(playlist);
    open.is_some_and(|open| play_planned(state, open))
}

/// Play `items` as Up Next, in this order, from the first.
pub(crate) fn play_list(state: &Rc<RefCell<PlayerState>>, items: Vec<PlaylistItem>) -> bool {
    let open = state.borrow().playlist.open_list(items);
    open.is_some_and(|open| play_planned(state, open))
}

pub(crate) fn save_m3u_playlist(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    status_toast: &StatusToast,
) -> bool {
    let result = state.borrow().playlist.save_m3u(path.clone());
    match result {
        Ok(saved) => {
            status_toast.show(&format!(
                "Playlist saved: {} item{}",
                saved.count,
                plural_s(saved.count)
            ));
            true
        }
        Err(m3u::SaveM3uError::Empty) => {
            status_toast.show("No playlist to save");
            false
        }
        Err(m3u::SaveM3uError::InvalidPath | m3u::SaveM3uError::Io(_)) => {
            eprintln!("Failed to save playlist '{}'", path.display());
            status_toast.show("Could not save playlist");
            false
        }
    }
}

/// Queue local media files and http(s) URLs around the loaded media per `mode`.
///
/// The session playlist drops entries that are not [`PlaylistItem::is_queueable`] first, as well
/// as repeats within the request: a local path without a media extension (the local load path
/// refuses it) and any URL that is not a credential-free http(s) URL with a host. Other schemes
/// stay out even when the URL load path would hand them to the engine, so a queued `edl://`,
/// `lavfi://` or `ok-player://` string never reaches `loadfile` on advance. What remains plays
/// through [`play_planned`] when it is reached.
pub(crate) fn queue_playlist_items(
    state: &Rc<RefCell<PlayerState>>,
    items: Vec<PlaylistItem>,
    mode: QueueInsertMode,
) -> QueueOutcome {
    let mut state = state.borrow_mut();
    let current = current_history_source(&state);
    // The queue keeps the page of a playlist under one address, however it was written.
    let as_kept = |item: &PlaylistItem| match item {
        PlaylistItem::Url(url) => PlaylistItem::Url(
            PlaylistPage::parse(url).map_or_else(|| url.clone(), PlaylistPage::into_url),
        ),
        PlaylistItem::Local(_) => item.clone(),
    };
    let asked: Vec<_> = items.iter().map(as_kept).collect();
    let outcome = state.playlist.queue(items, mode, current.as_ref());
    let added = match outcome {
        QueueOutcome::Queued(count) => Some(count),
        QueueOutcome::AlreadyQueued => Some(0),
        _ => None,
    };
    if added.is_some()
        && state.m3u_opening.choice().is_some()
        && let Some(current) = &current
    {
        let opening = &mut state.m3u_opening;
        opening.reader.queued_during_open(asked.clone(), current);
        if let Some((reader, _)) = &mut opening.previous {
            reader.queued_during_open(asked.clone(), current);
        }
    }
    if let (Some(added), Some(library)) = (added, state.library.upgrade()) {
        library.remember_queued(&state, &asked, added, mode);
    }
    outcome
}

pub(crate) fn queue_media_paths(
    state: &Rc<RefCell<PlayerState>>,
    paths: Vec<PathBuf>,
    mode: QueueInsertMode,
    status_toast: &StatusToast,
) -> bool {
    let items = paths.into_iter().map(PlaylistItem::Local).collect();
    let count = match queue_playlist_items(state, items, mode) {
        QueueOutcome::Queued(count) => count,
        QueueOutcome::NothingQueueable => {
            status_toast.show("Choose media files");
            return false;
        }
        QueueOutcome::NothingLoaded => {
            status_toast.show("Open local media first");
            return false;
        }
        QueueOutcome::AlreadyQueued => {
            status_toast.show("Already in queue");
            return false;
        }
    };

    let action = match mode {
        QueueInsertMode::Append => "Queued",
        QueueInsertMode::PlayNext => "Will play next",
    };
    status_toast.show(&format!("{action}: {count} item{}", plural_s(count)));
    true
}

pub(crate) fn plural_s(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
pub(crate) fn unique_media_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut unique = Vec::new();
    for path in paths {
        if is_media_path(&path) && !unique.iter().any(|existing| existing == &path) {
            unique.push(path);
        }
    }
    unique
}

/// Previous or next in play order, wrapping at both ends. A refused load leaves the cursor on
/// the playing item.
pub(crate) fn navigate_playlist(state: &Rc<RefCell<PlayerState>>, direction: isize) -> bool {
    let open = state.borrow().playlist.step(direction);
    open.is_some_and(|open| play_planned(state, open))
}

/// Play the Up Next item at `index`. The cursor is committed by index, so a repeated entry is
/// reached where it was picked.
pub(crate) fn jump_playlist_index(state: &Rc<RefCell<PlayerState>>, index: usize) -> bool {
    let current = state.borrow().playlist.list().current_index();
    if current == Some(index) {
        // The second click of two finds the page opening already.
        let opening = crate::queue_resume::page_opening(&state.borrow());
        if opening {
            choose(state);
            play_chosen_media(state); // also when it was paused meanwhile
        }
        if opening || crate::queue_resume::play_page(state, None) {
            return true;
        }
    }
    let open = state.borrow().playlist.choose(index);
    let played = open.is_some_and(|open| play_planned(state, open));
    if played {
        play_chosen_media(state);
    }
    played
}

/// The current file reached its end: the session playlist decides what follows. While a chooser
/// or drop open, or the current file's folder, is being read, the decision waits for the read
/// (#1031), and [`poll_playlist`] carries it out when it lands.
pub(crate) fn advance_playlist_on_eof(state: &Rc<RefCell<PlayerState>>) -> bool {
    state.borrow_mut().playlist.end_of_file();
    let answer = poll_playlist(state);
    if answer.toast.is_some() {
        state.borrow_mut().kept_notice = answer.toast; // the next poll shows it
    }
    answer.played
}

/// The engine played the current item to its end. Returns whether something follows it.
pub(crate) fn current_item_ended(
    state: &Rc<RefCell<PlayerState>>,
    entry: Option<i64>,
    path: Option<&str>,
    duration: Option<f64>,
) -> bool {
    let opens_again =
        current_history_source(&state.borrow()).is_some_and(|source| is_plain_address(&source));
    let repeats = state.borrow().playlist.list().repeat() == RepeatMode::One;
    let page = repeats.then(|| page_ended(state, duration)).flatten();
    if opens_again || !repeats || page.is_some_and(|page| page.watched) {
        // Play and the end of a restored item can both come between two polls, and only a poll
        // tells the history that it plays. One that ended while still paused, a song moved to
        // its end, leaves the history alone.
        if state.borrow().history.awaiting_play() {
            refresh_history(state);
        }
        finish_current_progress(state, entry, path, duration);
    }
    advance_playlist_on_eof(state)
}

/// A video of YouTube that repeats has ended: whether it begins again, and whether it was watched.
/// None for anything else, a broadcast among them.
fn page_ended(
    state: &Rc<RefCell<PlayerState>>,
    duration: Option<f64>,
) -> Option<okp_session::repeat_round::PageEnd> {
    let mut state = state.borrow_mut();
    let state = &mut *state;
    state.page_end = None;
    let is_page = state
        .current_url
        .as_deref()
        .is_some_and(okp_core::youtube_open::is_youtube_url);
    if !is_page || state.replay_engine_path.is_none() && !state.resolved_playback.is_youtube_vod() {
        return None;
    }
    let mpv = state.mpv.as_ref()?;
    let speed = mpv.observed_playback_state().speed.unwrap_or(1.0);
    let place = mpv.last_place();
    let end = state
        .round
        .page_ends(place, duration, speed, Instant::now());
    state.page_end = Some((state.source_generation, end));
    Some(end)
}

/// A web address that is no page of YouTube and no film of the library.
fn is_plain_address(item: &PlaylistItem) -> bool {
    matches!(item, PlaylistItem::Url(url)
        if !okp_core::jellyfin::is_direct_play(url)
            && !okp_core::youtube_open::is_youtube_url(url))
}

/// Whether the open film follows itself in its open stream (#1760).
fn repeats_in_place(state: &PlayerState) -> bool {
    use okp_session::repeat_round;
    state.media_load_state == network_media::MediaLoadState::Playing
        && state.resolved_engine_url.is_none()
        && state.replay_engine_path.is_none()
        && state
            .mpv
            .as_ref()
            .is_some_and(|mpv| mpv.observed_playback_state().duration.is_some())
        && current_history_source(state).is_some_and(|source| {
            repeat_round::repeats_in_place(&source) && state.playlist.repeats_current(&source)
        })
}

/// One engine poll: the engine stands still at the end of a film that repeats, and nowhere else.
/// From there the film goes back to its start. An end that is held when something else follows by
/// now is let go, and the file ends as any other.
pub(crate) fn sync_round(state: &Rc<RefCell<PlayerState>>, now: Instant) {
    use okp_session::repeat_round::{Look, NOT_STARTED, Step, broke_off};
    let (step, awaiting) = {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let again = repeats_in_place(state);
        let source = current_history_source(state);
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        let end = mpv.observed_end();
        let look = Look {
            position: mpv.observed_engine_position(),
            seeking: mpv.observed_playback_diagnostics().seeking,
            end,
            paused: mpv.observed_playback_state().paused,
            broke: end.is_some() && source.as_ref().is_some_and(broke_off),
            again,
        };
        let starting = state.round.is_starting();
        let step = state.round.look(look, now);
        if starting && !state.round.is_starting() && step == Step::Nothing {
            mpv.started_again();
        }
        if let Some(hold) = state.round.hold(again)
            && let Err(error) = mpv.hold_at_end(hold)
        {
            eprintln!("The end of the film could not be held: {error}");
        }
        (step, state.history.awaiting_play())
    };
    match step {
        Step::Nothing | Step::LetGo => {}
        Step::Failed(message) => fail_round(state, message),
        Step::Again { watched } => {
            if watched && !awaiting {
                film_repeats(state);
            }
            if !with_mpv(state, Mpv::start_again) {
                fail_round(state, NOT_STARTED);
            }
        }
    }
}

/// The connection broke: keep where the open film was played. The last poll can have seen the
/// target of a seek that never arrived.
fn keep_the_place(state: &Rc<RefCell<PlayerState>>) {
    let (url, place, library) = {
        let mut state = state.borrow_mut();
        let place = state.mpv.as_ref().and_then(Mpv::last_place);
        if let Some(place) = place {
            state.history.cut_short(place);
            crate::queue_resume::broke_off_at(&mut state, place);
        }
        (state.current_url.clone(), place, state.library.upgrade())
    };
    if let (Some(url), Some(place), Some(library)) = (url, place, library) {
        library.cut_short(&url, place);
    }
}

/// How `source` ended, when the engine read its web address itself.
fn web_end(state: &PlayerState, source: &PlaylistItem) -> WebEnd {
    let mpv = state.mpv.as_ref().filter(|_| {
        okp_session::repeat_round::is_plain_address(source)
            && state.resolved_engine_url.is_none()
            && state.replay_engine_path.is_none()
    });
    mpv.map(Mpv::web_end).unwrap_or_default()
}

/// The connection to the server broke, and the engine took that for the end of the film (#1762).
/// Returns whether it was so: a card says it, and the queue stays where it is.
pub(crate) fn film_broke_off(
    state: &Rc<RefCell<PlayerState>>,
    entry: Option<i64>,
    path: Option<&str>,
) -> bool {
    use okp_session::repeat_round::{broke_off, failure, reason, web_reason};
    let card = current_history_source(&state.borrow())
        .and_then(|source| {
            if broke_off(&source) {
                Some(reason(&source))
            } else {
                web_reason(web_end(&state.borrow(), &source))
            }
        })
        .and_then(failure);
    if !card.is_some_and(|card| apply_endfile_diagnostic(state, entry, path, card)) {
        return false;
    }
    keep_the_place(state);
    true
}

/// The open film was watched to its end and begins again. The player's own History has no films
/// of a library, so only the library is told.
fn film_repeats(state: &Rc<RefCell<PlayerState>>) {
    let (url, library) = {
        let state = state.borrow();
        (state.current_url.clone(), state.library.upgrade())
    };
    if let (Some(url), Some(library)) = (url, library) {
        library.repeated(&url);
    }
}

/// End the open film with a card that says `message`.
fn fail_round(state: &Rc<RefCell<PlayerState>>, message: &str) {
    if let Some(mpv) = state.borrow().mpv.as_ref() {
        // Stopped first: an end that is let go would be taken for the end of the film.
        if let Err(error) = mpv.stop_sync() {
            eprintln!("The film could not be stopped: {error}");
        }
        mpv.started_again();
    }
    if let Some(card) = okp_session::repeat_round::failure(message) {
        apply_endfile_diagnostic(state, None, None, card);
    }
    if message == okp_session::repeat_round::BROKE_OFF {
        keep_the_place(state);
    }
    let mut state = state.borrow_mut();
    let state = &mut *state;
    if let Some(hold) = state.round.hold(false)
        && let Some(mpv) = state.mpv.as_ref()
        && let Err(error) = mpv.hold_at_end(hold)
    {
        eprintln!("The end of the film could not be let go: {error}");
    }
}

pub(crate) fn move_playlist_item(state: &Rc<RefCell<PlayerState>>, from: usize, to: usize) -> bool {
    move_row(state, |queue| queue.reorder(from, to))
}

pub(crate) fn play_playlist_item_next(state: &Rc<RefCell<PlayerState>>, index: usize) -> bool {
    move_row(state, |queue| queue.play_next(index))
}

fn move_row(
    state: &Rc<RefCell<PlayerState>>,
    apply: impl FnOnce(&mut SessionPlaylist) -> bool,
) -> bool {
    let mut state = state.borrow_mut();
    let moved = apply(&mut state.playlist);
    if moved && let Some(library) = state.library.upgrade() {
        library.remember_order(&state);
    }
    moved
}

pub(crate) fn remove_playlist_item(state: &Rc<RefCell<PlayerState>>, index: usize) -> bool {
    let mut state = state.borrow_mut();
    let row = state.playlist.list().get(index).cloned();
    let removed = state.playlist.remove(index);
    if removed && let (Some(row), Some(library)) = (row, state.library.upgrade()) {
        // The same file can stand in the queue once more.
        let left = state.playlist.list().items();
        library.forget_rows(|gone| *gone == row && !left.contains(gone));
    }
    removed
}

pub(crate) fn clear_playlist_queue(state: &Rc<RefCell<PlayerState>>) -> bool {
    let mut state = state.borrow_mut();
    let rows = state.playlist.list().items().to_vec();
    let cleared = state.playlist.clear_queue();
    if cleared && let Some(library) = state.library.upgrade() {
        library.forget_rows(|gone| rows.contains(gone));
    }
    cleared
}

pub(crate) fn restart_current_file(state: &Rc<RefCell<PlayerState>>) -> bool {
    let page = state
        .borrow()
        .current_url
        .clone()
        .filter(|url| okp_core::youtube_open::is_youtube_url(url));
    if let Some(page) = page {
        return restart_page(state, page);
    }
    let (path, entry) = {
        let state = state.borrow();
        let Some(path) = state.current_file.clone() else {
            return false;
        };
        let Some(mpv) = state.mpv.as_ref() else {
            return false;
        };
        let entry = match mpv.load_file_async(&path) {
            Ok(entry) => entry,
            Err(error) => {
                eprintln!("Failed to repeat '{}': {error}", path.display());
                return false;
            }
        };
        (path, entry)
    };

    let source = PlaylistItem::Local(path);
    let mut state = state.borrow_mut();
    state.current_engine_entry = entry;
    state.pending_resume = None;
    state.pending_preferences = state
        .history
        .repeat_choices(&source)
        .map(|choices| (source, choices));
    true
}

/// Play the video of YouTube that has ended once more, or leave it to wait for Play.
///
/// Its stream is not sought back to the start: when the address no longer works the engine would
/// play on without the picture, and say nothing. It is loaded anew, from the address that is still
/// known if it is good, and a saved copy from the disk.
fn restart_page(state: &Rc<RefCell<PlayerState>>, page: String) -> bool {
    let end = state.borrow_mut().page_end.take();
    let generation = state.borrow().source_generation;
    let again = end.is_some_and(|(of, end)| of == generation && end.again);
    let source = PlaylistItem::Url(page.clone());
    if !again {
        let row = crate::queue_resume::current_row(&state.borrow(), &source);
        match row {
            Some(row) => crate::queue_resume::wait_for_play(state, row, 0.0),
            None => clear_loaded_media_state(state), // its row is gone
        }
        return false;
    }
    if state.borrow().replay_engine_path.is_some() {
        let loaded = load_copy_again(&state.borrow());
        match loaded {
            Some(Ok(entry)) => {
                let mut state = state.borrow_mut();
                state.current_engine_entry = entry;
                state.media_load_state = network_media::MediaLoadState::Loading;
                state.last_load_diagnostic = None;
            }
            Some(Err(error)) => {
                eprintln!("Failed to repeat the saved copy: {error}");
                return fallback_cached_replay_to_url(state, None);
            }
            None => return false,
        }
    } else {
        reopen_url_from(&mut state.borrow_mut(), page, None);
    }
    let mut state = state.borrow_mut();
    let state = &mut *state;
    state.round.opened();
    state.pending_resume = None;
    // Not at its end, should the player close before it plays.
    state.queue_resume.opens(source.clone(), 0.0);
    // A new viewing for History, which has ended the one before.
    let automatic = okp_core::history::HistoryOpenIntent::Automatic;
    state.history.dispatched(source, true, automatic);
    if state.playlist.is_private() {
        chosen_in_private(state);
    }
    true
}

/// Load the saved copy that has just played from the disk once more.
fn load_copy_again(state: &PlayerState) -> Option<Result<Option<i64>, okp_mpv::MpvError>> {
    let path = state.replay_engine_path.as_ref()?;
    let title = state.resolved_url_title.as_deref().unwrap_or("YouTube");
    let options = [
        ("ytdl", "no".to_owned()),
        ("force-media-title", title.to_owned()),
    ];
    load_new_source(state, |mpv| match path.to_str() {
        Some(target) => mpv.load_with_file_options(target, &options),
        None => mpv.load_file_async(path),
    })
}

/// Seek the loaded media to `seconds` without reloading it, as an explicit launch position: an
/// `ok-player:` link that opens the item already playing, with a start time. A source that is
/// still loading takes the position as soon as its duration is known, like a launch resume.
pub(crate) fn seek_current_media_to(state: &Rc<RefCell<PlayerState>>, seconds: f64) {
    {
        let mut state = state.borrow_mut();
        let source_generation = state.source_generation;
        state.pending_resume = Some(PendingResume {
            source_generation,
            target: launch_args::ResumeTarget {
                seconds,
                origin: launch_args::ResumeOrigin::ExplicitLaunch,
            },
        });
    }
    if let Some(duration) = observed_playback(state).and_then(|playback| playback.duration) {
        try_pending_resume(state, duration);
    }
}

/// Seek to where the open source starts, once it has loaded and its length is known. Until
/// then the engine can still show the length of the file before and would seek in that one.
pub(crate) fn try_pending_resume(state: &Rc<RefCell<PlayerState>>, duration: f64) {
    let load_state = state.borrow().media_load_state;
    match load_state {
        network_media::MediaLoadState::Loading => return,
        network_media::MediaLoadState::Failed => {
            state.borrow_mut().pending_resume = None;
            return;
        }
        _ => {}
    }
    if !duration.is_finite() || duration <= 0.0 {
        return;
    }

    let pending = {
        let state = state.borrow();
        state.pending_resume
    };
    let Some(pending) = pending else {
        return;
    };

    if state.borrow().source_generation != pending.source_generation {
        state.borrow_mut().pending_resume = None;
        return;
    }

    let key = current_history_source(&state.borrow())
        .map(|source| source.history_key())
        .unwrap_or_default();
    let Some(target) = pending.target.seek_position(&key, duration) else {
        state.borrow_mut().pending_resume = None;
        return;
    };

    if seek_absolute(state, target) {
        if pending.target.origin == launch_args::ResumeOrigin::ExplicitLaunch {
            eprintln!("Applied explicit launch resume at {target:.3}s");
        }
        state.borrow_mut().pending_resume = None;
    }
}

pub(crate) fn try_pending_launch_tracks(state: &Rc<RefCell<PlayerState>>) {
    let Some(pending) = state.borrow_mut().pending_launch_tracks.take() else {
        return;
    };
    if state.borrow().source_generation != pending.source_generation {
        return;
    }

    use okp_core::hand_picked_tracks::TrackSlot;
    let state = &mut *state.borrow_mut();
    if let Some(selection) = pending.audio {
        let id = track_selection_id(selection);
        match state.mpv.as_ref().map(|mpv| mpv.select_audio(id)) {
            Some(Err(error)) => eprintln!("Failed to apply launch audio track hint: {error}"),
            _ => crate::file_choices::named_by_link(state, TrackSlot::Audio, id),
        }
    }
    if let Some(selection) = pending.subtitle {
        let id = track_selection_id(selection);
        crate::file_choices::before_subtitles(state, Some(id), None);
        match state.mpv.as_ref().map(|mpv| mpv.select_subtitle(id)) {
            Some(Err(error)) => eprintln!("Failed to apply launch subtitle track hint: {error}"),
            _ => crate::file_choices::named_by_link(state, TrackSlot::Subtitle, id),
        }
    }
}

fn track_selection_id(selection: launch_args::TrackSelection) -> Option<i64> {
    match selection {
        launch_args::TrackSelection::Off => None,
        launch_args::TrackSelection::Id(id) => Some(i64::from(id)),
    }
}

pub(crate) fn reset_storyboard_state(state: &mut PlayerState) {
    if let Some(cancel) = state.storyboard_cancel.take() {
        cancel.store(true, std::sync::atomic::Ordering::Release);
    }
    state.storyboard = None;
    state.storyboard_frames.clear();
    state.chapter_thumbnails.clear();
    state.storyboard_fetch_started = false;
    state.storyboard_timeline = None;
}

/// Something else opens. The saved queue that nobody has seen goes, unless that is of a private
/// session: such a film costs it nothing, also when it opens, moves on or is closed after the session.
fn replaces_saved_queue(state: &mut PlayerState, private: bool) {
    if !private && !state.opening_from_private {
        state.queue_resume.replaces();
    }
}

/// `resolving` names the page the resolver starts on next, whose Open URL dialog prefetch
/// survives for that start to adopt (#1340); every other new source ends the prefetch.
fn advance_source_generation(
    state: &mut PlayerState,
    next: Option<&PlaylistItem>,
    resolving: Option<&str>,
) {
    // Whatever opens or closes wins over a queue that is still coming back. One that nobody has seen
    // stays on disk: see `replaces_saved_queue`.
    state.queue_resume.leaves();
    state.resolved_playback.clear();
    match resolving {
        Some(url) => state.url_resolver.cancel_for_open(url),
        None => state.url_resolver.cancel(),
    }
    state.resolved_engine_url = None;
    state.resolved_url_title = None;
    state.engine_title_is_display_only = false;
    state.pending_signed_metadata = None;
    state.resolved_youtube = None;
    state.resolved_web_page = None;
    reset_storyboard_state(state);
    state.presented_generation = None;
    if let Some(cover) = &state.picture_cover {
        cover.opens(state, next);
    }
    state.replay_engine_path = None;
    state.replay_cache_pin = None;
    state.replay_cache.source_changed();
    state.url_history_load_confirmed = false;
    state.source_generation = state.source_generation.wrapping_add(1);
    state.subtitle_commands.clear();
    state.pending_subtitles_overruled = false;
    state.round.opened();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.started_again();
    }
    state.current_engine_entry = None;
    state.current_video_dimensions = None;
    state
        .initial_window_fit
        .begin_source(state.source_generation);
    state.seek_generation = 0;
}

pub(crate) fn try_pending_playback_preferences(state: &Rc<RefCell<PlayerState>>) {
    let pending = {
        let state = state.borrow();
        state.pending_preferences.clone()
    };
    let Some((source, preferences)) = pending else {
        return;
    };

    let is_current = {
        let state = state.borrow();
        source.is_current(state.current_file.as_deref(), state.current_url.as_deref())
    };
    if !is_current {
        state.borrow_mut().pending_preferences = None;
        return;
    }

    {
        let state = &mut *state.borrow_mut();
        if let Some(mpv) = state.mpv.as_ref() {
            let chosen = okp_session::history::mpv_file_choices(mpv, &preferences);
            let (first, second) = (chosen.subtitle, chosen.secondary_subtitle);
            crate::file_choices::before_subtitles(state, first, second);
        }
    }
    let (result, video_available) = {
        let state = state.borrow();
        // Not the picture's size: that is known only once a frame was drawn, which can be
        // after this one chance to restore the choices.
        let video_available = state
            .mpv
            .as_ref()
            .is_some_and(|mpv| mpv.observed_audio_metadata().is_none());
        (
            state.mpv.as_ref().map(|mpv| {
                okp_session::history::apply_mpv_file_choices(mpv, &preferences, video_available)
            }),
            video_available,
        )
    };

    match result {
        Some(Ok(())) => {
            let mut state = state.borrow_mut();
            state.video_transform = if video_available {
                preferences.video_geometry.unwrap_or_default().normalized()
            } else {
                VideoGeometry::default()
            };
            state.pending_preferences = None;
        }
        Some(Err(error)) => eprintln!("Failed to restore playback preferences: {error}"),
        None => {}
    }
}

pub(crate) fn apply_video_geometry_to_mpv(
    mpv: &Mpv,
    geometry: VideoGeometry,
) -> Result<(), okp_mpv::MpvError> {
    mpv.apply_video_geometry(geometry)
}

pub(crate) fn save_current_preferences(state: &Rc<RefCell<PlayerState>>) {
    save_current_preferences_impl(state, None, None, None);
}

/// Persist the subtitle delay just sent to mpv instead of re-reading the
/// asynchronous observed snapshot, which may still expose the previous value.
pub(crate) fn save_current_preferences_with_subtitle_delay(
    state: &Rc<RefCell<PlayerState>>,
    subtitle_delay: f64,
) {
    save_current_preferences_impl(state, Some(subtitle_delay), None, None);
    crate::file_choices::delay_asked(&mut state.borrow_mut());
    refresh_delay_labels(&mut state.borrow_mut());
}

/// Persist the subtitle scale just sent to mpv instead of re-reading the asynchronous observed
/// snapshot, which may still expose the previous value.
pub(crate) fn save_current_preferences_with_subtitle_scale(
    state: &Rc<RefCell<PlayerState>>,
    subtitle_scale: f64,
) {
    save_current_preferences_impl(state, None, Some(subtitle_scale), None);
}

/// Save preferences right after applying an audio delay, persisting the value
/// that was just set instead of re-reading `observed_audio_delay()`. The async
/// pump snapshot may still report the previous delay, so re-reading it here
/// could persist a stale value — a reset to `0` would otherwise re-save the old
/// `+500 ms`.
pub(crate) fn save_current_preferences_with_audio_delay(
    state: &Rc<RefCell<PlayerState>>,
    audio_delay: f64,
) {
    save_current_preferences_impl(state, None, None, Some(audio_delay));
}

fn save_current_preferences_impl(
    state: &Rc<RefCell<PlayerState>>,
    subtitle_delay_override: Option<f64>,
    subtitle_scale_override: Option<f64>,
    audio_delay_override: Option<f64>,
) {
    let mut state = state.borrow_mut();
    let Some(preferences) = state.mpv.as_ref().map(read_current_playback_preferences) else {
        return;
    };
    let choice = playback_preferences_with_overrides(
        preferences,
        subtitle_delay_override,
        subtitle_scale_override,
        audio_delay_override,
    );
    // Written with the history's next save, as on macOS: a slider or a held key sends many.
    crate::file_choices::chose(&mut state, choice);
}

pub(crate) fn save_current_video_geometry(
    state: &Rc<RefCell<PlayerState>>,
    geometry: VideoGeometry,
) {
    if current_history_source(&state.borrow()).is_none() {
        return;
    }
    state
        .borrow_mut()
        .history
        .choose(history::PlaybackPreferences {
            video_geometry: Some(geometry.normalized()),
            ..history::PlaybackPreferences::default()
        });
}

pub(crate) fn playback_preferences_with_overrides(
    mut preferences: history::PlaybackPreferences,
    subtitle_delay: Option<f64>,
    subtitle_scale: Option<f64>,
    audio_delay: Option<f64>,
) -> history::PlaybackPreferences {
    if let Some(subtitle_delay) = subtitle_delay {
        preferences.subtitle_delay = finite_option(subtitle_delay);
    }
    if let Some(subtitle_scale) = subtitle_scale {
        preferences.subtitle_scale = finite_option(subtitle_scale);
    }
    if let Some(audio_delay) = audio_delay {
        preferences.audio_delay = finite_option(audio_delay);
    }
    preferences
}

/// What the engine shows of the choices that hold for every file. Tracks and delays are not among
/// them: they belong to one file, and History hears of them when the viewer chooses them.
pub(crate) fn read_current_playback_preferences(mpv: &Mpv) -> history::PlaybackPreferences {
    history::PlaybackPreferences {
        subtitle_scale: finite_option(mpv.observed_subtitle_scale()),
        speed: finite_option(mpv.observed_speed()),
        // Volume stays global on Linux; a per-file volume another shell recorded is
        // left as it is by the merge.
        ..history::PlaybackPreferences::default()
    }
}

pub(crate) fn finite_option(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

pub(crate) fn read_playback_speed(state: &Rc<RefCell<PlayerState>>) -> f64 {
    state
        .borrow()
        .mpv
        .as_ref()
        .map(|mpv| mpv.observed_speed())
        .and_then(finite_option)
        .unwrap_or(1.0)
}

pub(crate) fn format_speed(speed: f64) -> String {
    format!("{:.2}×", speed.clamp(0.25, 4.0))
}

pub(crate) fn speed_matches(left: f64, right: f64) -> bool {
    (left - right).abs() < 0.005
}

/// Save where the current media is now: the window closes, the media closes, or the shell is
/// about to restart. The session history keeps its own cadence otherwise (every 10 s while
/// playing, on pause, when other media opens). A save never marks the media finished: end of
/// file is recorded by [`finish_current_progress`] alone (#766).
pub(crate) fn save_current_progress(state: &Rc<RefCell<PlayerState>>) {
    refresh_history(state);
    record_observed_progress(state);
    crate::file_choices::settle_server_film(&mut state.borrow_mut());
    state.borrow_mut().history.save_progress();
}

/// The engine shows what the viewer chose a moment later, and what waits for Play is not looked at
/// as what plays is. The choices of the file itself come first, once they are applied.
pub(crate) fn look_at_waiting_choices(state: &mut PlayerState) {
    if state.history.waits_with_choices()
        && state.pending_preferences.is_none()
        && let Some(mpv) = state.mpv.as_ref()
    {
        let choices = read_current_playback_preferences(mpv);
        state.history.observe_choices(choices);
    }
}

/// What the engine shows of the open media, for the session history: its status, position
/// and title. Runs on every engine poll; the history decides when to save.
pub(crate) fn refresh_history(state: &Rc<RefCell<PlayerState>>) {
    keep_pictures_with_history(&mut state.borrow_mut());
    look_at_waiting_choices(&mut state.borrow_mut());
    crate::playback::keep_waiting_after_play_was_taken_back(&mut state.borrow_mut());
    crate::file_choices::add_server_subtitles(&mut state.borrow_mut());
    crate::file_choices::follow_delays(&mut state.borrow_mut());
    crate::file_choices::delay_waited(&mut state.borrow_mut());
    crate::youtube_captions::poll(state);
    crate::file_choices::follow_text_direction(&mut state.borrow_mut());
    let (report, jellyfin) = {
        let state = state.borrow();
        let source = current_history_source(&state);
        // One report: the place and whether it is one go together.
        let (playback, seeking) = state
            .mpv
            .as_ref()
            .map(Mpv::observed_playback_with_diagnostics)
            .map(|(playback, it)| (playback, it.arriving()))
            .unzip();
        let seeking: Option<okp_mpv::SeekUnderWay> = seeking.flatten();
        let status = match (source.is_some(), state.media_load_state, &playback) {
            (false, _, _) => okp_core::player::PlaybackStatus::Idle,
            (true, network_media::MediaLoadState::Loading, _) => {
                okp_core::player::PlaybackStatus::Opening
            }
            (true, network_media::MediaLoadState::Playing, Some(playback)) if playback.paused => {
                okp_core::player::PlaybackStatus::Paused
            }
            (true, network_media::MediaLoadState::Playing, Some(_)) => {
                okp_core::player::PlaybackStatus::Playing
            }
            _ => okp_core::player::PlaybackStatus::Idle,
        };
        let time_pos = playback.as_ref().and_then(|playback| playback.time_pos);
        let duration = playback.as_ref().and_then(|playback| playback.duration);
        // A Jellyfin film is kept out of this history; the library follows it instead.
        let jellyfin = state.library.upgrade().map(|library| {
            let open = match &source {
                Some(PlaylistItem::Url(url)) if okp_core::jellyfin::is_direct_play(url) => {
                    Some(url.clone())
                }
                _ => None,
            };
            let playhead = match status {
                okp_core::player::PlaybackStatus::Playing
                | okp_core::player::PlaybackStatus::Paused => {
                    // Private playback records only what was played, even on leaving.
                    crate::jellyfin_viewing::Playhead::from_clock(
                        time_pos.filter(|_| !state.private_session || seeking.is_none()),
                        duration,
                        status == okp_core::player::PlaybackStatus::Playing,
                        seeking,
                    )
                }
                _ => None,
            };
            let video = matches!(
                status,
                okp_core::player::PlaybackStatus::Opening
                    | okp_core::player::PlaybackStatus::Playing
            ) && state.lanes.active() == okp_core::media_lanes::MediaLane::Video;
            (library, open, playhead, state.private_session, video)
        });
        let report = EngineReport {
            status,
            time_pos,
            arriving: seeking,
            duration,
            title: source
                .as_ref()
                .map(|source| history_title_update(&state, source)),
            ..EngineReport::default()
        };
        (report, jellyfin)
    };
    let _ = state.borrow_mut().history.refresh(report);
    if let Some((library, open, playhead, private, video)) = jellyfin {
        library.stills_give_way(video);
        library.follow_playback(open.as_deref(), playhead, private);
    }
}

/// The title the history keeps for `source`: the page title for a URL (a cached replay keeps
/// the one recorded when it streamed), the NFO title for a local file.
fn history_title_update(
    state: &PlayerState,
    source: &PlaylistItem,
) -> okp_core::nfo_metadata::HistoryTitleUpdate {
    match source {
        PlaylistItem::Url(_) if state.replay_engine_path.is_some() => {
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve
        }
        PlaylistItem::Url(_) => {
            // The engine's metadata snapshot can be absent at load or shutdown.
            // The URL's display name is only a UI fallback, not a title update.
            let title = state
                .resolved_url_title
                .as_deref()
                .filter(|title| !title.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    (!state.engine_title_is_display_only)
                        .then(|| state.mpv.as_ref().and_then(Mpv::observed_media_info))
                        .flatten()
                        .map(|info| info.title)
                        .filter(|title| !title.trim().is_empty())
                });
            title.map_or(
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
                okp_core::nfo_metadata::HistoryTitleUpdate::Set,
            )
        }
        PlaylistItem::Local(_) => state
            .current_nfo_title
            .history_update(state.private_session),
    }
}

/// Every 10 s: the speed and the subtitle size the engine shows go to the
/// history, which remembers them for its next open (a change only, written with its next
/// save), and its progress goes to the companion reporter.
pub(crate) fn record_observed_progress(state: &Rc<RefCell<PlayerState>>) {
    let snapshot = {
        let state = state.borrow();
        let Some(source) = current_history_source(&state) else {
            return;
        };
        if !state.history.follows_loaded() {
            return;
        }
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        (
            source,
            mpv.observed_playback_state(),
            read_current_playback_preferences(mpv),
            state.private_session,
        )
    };
    let (source, playback, preferences, private_session) = snapshot;
    let mut state = state.borrow_mut();
    state.history.observe_choices(preferences);
    let unnamed = names_nothing(&state);
    let position = playback.time_pos.unwrap_or(0.0);
    let youtube = if let Some(duration) = playback
        .duration
        .filter(|duration| duration.is_finite() && *duration > 0.0)
        && position.is_finite()
    {
        state.progress_reporter.observe(
            private_session || unnamed,
            &source.history_key(),
            position,
            duration,
            false,
        );
        // A history cleared while this plays stays cleared, on the YouTube page too.
        (!private_session && !state.history.is_source_suppressed(&source))
            .then(|| state.youtube.upgrade().map(|view| (view, duration)))
            .flatten()
    } else {
        None
    };
    drop(state);
    if let Some((view, duration)) = youtube {
        view.progress(&source, position, duration, false);
    }
}

/// The write half of a progress save, for tests that record a sample for `source` without an
/// engine: record what `playback` observed and save the history.
#[cfg(test)]
pub(crate) fn record_progress_sample(
    state: &mut PlayerState,
    source: &PlaylistItem,
    playback: &okp_mpv::PlaybackState,
    preferences: history::PlaybackPreferences,
    private_session: bool,
    title_update: okp_core::nfo_metadata::HistoryTitleUpdate,
) {
    let position = playback.time_pos.unwrap_or(0.0);
    let duration = playback
        .duration
        .filter(|duration| duration.is_finite() && *duration > 0.0);

    state.history.record_sample(
        source,
        duration.map(|duration| (position, duration)),
        private_session,
        title_update,
    );
    state
        .history
        .record_source_preferences(source, preferences, private_session);
    state.history.save();
    let unnamed = names_nothing(state);
    if let Some(duration) = duration.filter(|_| position.is_finite()) {
        state.progress_reporter.observe(
            private_session || unnamed,
            &source.history_key(),
            position,
            duration,
            false,
        );
    }
}

/// The engine loaded the open source (`FileLoaded`): the session history follows it from here,
/// records a URL at once (a live stream may never report a duration), and hands back the
/// choices remembered for it, which [`try_pending_playback_preferences`] applies.
pub(crate) fn history_media_loaded(state: &Rc<RefCell<PlayerState>>) {
    let (source, report) = {
        let state = state.borrow();
        if state.media_load_state != network_media::MediaLoadState::Playing {
            return;
        }
        let Some(source) = current_history_source(&state) else {
            return;
        };
        let playback = state.mpv.as_ref().map(Mpv::observed_playback_state);
        let report = EngineReport {
            loaded: true,
            status: if playback.as_ref().is_some_and(|playback| playback.paused) {
                okp_core::player::PlaybackStatus::Paused
            } else {
                okp_core::player::PlaybackStatus::Playing
            },
            time_pos: playback.as_ref().and_then(|playback| playback.time_pos),
            duration: playback.as_ref().and_then(|playback| playback.duration),
            title: Some(history_title_update(&state, &source)),
            ..EngineReport::default()
        };
        (source, report)
    };
    let mut state = state.borrow_mut();
    if matches!(source, PlaylistItem::Url(_)) {
        state.url_history_load_confirmed = true;
    }
    let remembered = state.history.refresh(report).apply;
    crate::file_choices::loaded(&mut state, source, remembered);
    crate::file_choices::ask_for_server_subtitles(&mut state);
}

/// Capture only after the engine has presented the loaded source. FileLoaded can
/// precede decoder restart and still expose the previous video's screenshot frame.
pub(crate) fn record_ready_url_poster(state: &Rc<RefCell<PlayerState>>, engine_path: Option<&str>) {
    let Some(engine_path) = engine_path else {
        return;
    };
    let Some(_source) = current_load_failure_source(state) else {
        return;
    };
    if !current_engine_path_matches(state, engine_path) {
        return;
    }
    let mut state = state.borrow_mut();
    state.presented_generation = Some(state.source_generation);
}

/// The posters of online sources, one cache for the page thumbnails and the frames.
pub(crate) fn url_posters(
    state: &mut PlayerState,
) -> &mut okp_session::url_poster::SessionUrlPosters {
    let private = state.private_session;
    state.url_posters.get_or_insert_with(|| {
        // Test players must never touch the desktop user's posters.
        let cache_dir = (!cfg!(test)).then(thumbnails::cache_base);
        let posters = okp_session::url_poster::SessionUrlPosters::new(cache_dir)
            .with_frame_size(thumbnails::POSTER_WIDTH, thumbnails::POSTER_HEIGHT);
        posters.set_private(private);
        posters
    })
}

/// Whether History keeps `url`, and so may its poster.
fn history_records(state: &PlayerState, url: &str) -> bool {
    state.history.records(&PlaylistItem::Url(url.to_owned()))
}

/// Keep the picture of a page for History, at once or when it plays. Returns whether it is fetched
/// now.
pub(crate) fn store_thumbnail(
    state: &mut PlayerState,
    url: &str,
    thumbnail: Option<&str>,
    private: bool,
) -> bool {
    if !history_records(state, url) {
        return false;
    }
    let now = state
        .history
        .keeps_pictures_of(&PlaylistItem::Url(url.to_owned()));
    let posters = url_posters(state);
    posters.set_private(private);
    if now {
        posters.fetch(url, thumbnail)
    } else {
        posters.hold(url, thumbnail);
        false
    }
}

/// Pass on what plays and send the capture the session asks for. True when a poster changed.
pub(crate) fn poll_url_posters(state: &Rc<RefCell<PlayerState>>) -> bool {
    if may_capture_url_poster(&state.borrow()) {
        url_posters(&mut state.borrow_mut());
    }
    let state = state.borrow();
    let Some(posters) = &state.url_posters else {
        return false;
    };
    let mpv = state.mpv.as_ref();
    let playback = mpv.map(Mpv::observed_playback_state);
    let playing = state
        .current_url
        .as_deref()
        .filter(|_| may_capture_url_poster(&state))
        .map(|url| okp_session::url_poster::PlayingUrl {
            url,
            source_generation: state.source_generation,
            position: playback.as_ref().and_then(|playback| playback.time_pos),
            duration: playback.as_ref().and_then(|playback| playback.duration),
        });
    if let Some(playing) = &playing {
        posters.fetch_held(playing.url);
    }
    let sent = posters.poll_frame(playing, |request_id| {
        mpv.ok_or_else(|| "media closed".to_owned())?
            .screenshot_raw_async_with_userdata(false, request_id)
            .map_err(|error| error.to_string())
    });
    if sent {
        // `vo=libmpv` completes a paused capture only once a frame is rendered.
        if let Some(render_loop) = state.native_render_loop.as_ref() {
            render_loop.render_for_screenshot();
        }
        crate::mpv_bridge::request_video_redraw(&state);
    }
    posters.take_changed()
}

/// Whether the engine shows an online source that History lists.
pub(crate) fn may_capture_url_poster(state: &PlayerState) -> bool {
    !state.private_session
        && !state.history.awaiting_play()
        && state.url_history_load_confirmed
        && state.media_load_state == network_media::MediaLoadState::Playing
        && state.presented_generation == Some(state.source_generation)
        && state
            .current_url
            .as_deref()
            .is_some_and(|url| history_records(state, url))
}

/// Record that the current file was watched to its end.
///
/// This deliberately does not go through [`save_current_progress`]: that reads the
/// position and duration the engine is observing, and at end of file the engine has
/// already unloaded the source and observes neither, so the completion was silently
/// dropped and the last periodic position sample stood instead ([#766]). Finishing is
/// driven by the lifecycle event alone.
///
/// [#766]: https://github.com/BeFeast/ok-player/issues/766
pub(crate) fn finish_current_progress(
    state: &Rc<RefCell<PlayerState>>,
    ended_entry: Option<i64>,
    ended_path: Option<&str>,
    ended_duration: Option<f64>,
) {
    // The same staleness rule the asynchronous `EndFile` diagnostics use. A queued end
    // of file for the previous source can be drained after the user has opened another
    // one, and finishing needs no engine state at all, so without this guard it would
    // happily mark the newly opened file watched and erase its resume point.
    let Some(_current_source) = current_load_failure_source(state) else {
        return;
    };
    if is_stale_source_event(state, ended_entry, ended_path) {
        eprintln!("ignoring stale EndFile completion for a superseded source");
        return;
    }

    let (private_session, source) = {
        let state = state.borrow();
        let Some(source) = current_history_source(&state) else {
            return;
        };
        (state.private_session, source)
    };
    if let PlaylistItem::Url(url) = &source
        && let Some(library) = state.borrow().library.upgrade()
    {
        library.reached_end(url);
    }

    let (youtube, youtube_duration) = {
        let mut state = state.borrow_mut();
        // The session history marks the media it follows finished and saves.
        let followed = state.history.refresh(EngineReport {
            status: okp_core::player::PlaybackStatus::Ended,
            end_reason: Some(okp_core::player::EndReason::Eof),
            ..EngineReport::default()
        });
        let duration = followed
            .finished
            .flatten()
            .filter(|value| value.is_finite() && *value > 0.0)
            .or_else(|| ended_duration.filter(|value| value.is_finite() && *value > 0.0));
        // With no history row changed (a clip shorter than the persistence interval, an open that
        // went straight to the end, a private session) finishing must not start listing files
        // that were never listed, so the history stays untouched — but reporting progress and
        // listing a file in History are independent concerns, and the reporter's end-of-file
        // contract still owes the sink its completion. The engine has already unloaded and
        // observes no duration, so report from the last one the pump observed for the ended
        // source, carried on the `EndFile` event (#768).
        //
        // Reported at the end of the file, not at the zero the history entry now holds:
        // those are different questions. Zero is where the next open should start; the end
        // is how far this viewing got, and every observation the reporter is handed also
        // emits a progress fraction. Reporting zero here would hand a sink a completed file
        // sitting at 0%, and would say so even when the `Watched` event is suppressed
        // because an earlier sample already crossed the threshold.
        if let Some(duration) = duration {
            let unnamed = names_nothing(&state);
            state.progress_reporter.observe(
                private_session || unnamed,
                &source.history_key(),
                duration,
                duration,
                true,
            );
        }
        let youtube = (!private_session && !state.history.is_source_suppressed(&source))
            .then(|| state.youtube.upgrade())
            .flatten();
        (youtube, duration.unwrap_or_default())
    };
    if let Some(view) = youtube {
        view.progress(&source, 0.0, youtube_duration, true);
    }
}

pub(crate) fn current_engine_path_matches(
    state: &Rc<RefCell<PlayerState>>,
    engine_path: &str,
) -> bool {
    let state = state.borrow();
    if let Some(path) = state.replay_engine_path.as_ref() {
        return path.to_string_lossy() == engine_path;
    }
    if let Some(url) = state.resolved_engine_url.as_ref() {
        return url == engine_path;
    }
    state.current_url.as_ref().map_or_else(
        || {
            state
                .current_file
                .as_ref()
                .is_some_and(|path| path.to_string_lossy() == engine_path)
        },
        |url| url == engine_path,
    )
}

pub(crate) fn reopen_url_for_retry(player: &mut PlayerState, url: String) {
    let resume_from = player
        .mpv
        .as_ref()
        .and_then(|mpv| mpv.observed_playback_state().time_pos)
        .filter(|position| *position > 1.0);
    reopen_url_from(player, url, resume_from);
}

/// Load the open page once more from `resume_from`. What was chosen for it stays.
pub(crate) fn reopen_url_from(player: &mut PlayerState, url: String, resume_from: Option<f64>) {
    player.resolved_playback.clear();
    if let Some(mpv) = &player.mpv {
        let _ = mpv.stop();
    }
    player.current_engine_entry = None;
    player.resolved_engine_url = None;
    player.media_load_state = network_media::MediaLoadState::Loading;
    player.last_load_diagnostic = None;
    let options = configured_raw_mpv_options(&player.settings);
    player.url_resolver.set_mpv_options(options);
    let request_id = player.source_generation;
    player
        .url_resolver
        .start_when_ready(url, resume_from, request_id);
}

/// If the engine rejected a direct guest stream or a reused cached stream,
/// switch to the racing extractor (guest) or resolve afresh (cached) in place
/// without surfacing a premature error card (#1250).
pub(crate) fn fallback_guest_or_kept_stream(
    state: &Rc<RefCell<PlayerState>>,
    engine_path: Option<&str>,
) -> bool {
    if engine_path.is_some_and(|path| !current_engine_path_matches(state, path)) {
        return false;
    }
    if crate::av1_choice::give_up(state) {
        return true;
    }
    let url = {
        let state = state.borrow();
        if state.resolved_engine_url.is_none() || state.replay_engine_path.is_some() {
            return false;
        }
        let Some(url) = state.current_url.clone() else {
            return false;
        };
        url
    };
    let mut player = state.borrow_mut();
    if player.url_resolver.fall_back_from_guest(&url) {
        player.resolved_engine_url = None;
        player.media_load_state = network_media::MediaLoadState::Loading;
        player.last_load_diagnostic = None;
        return true;
    }
    if player.url_resolver.retry_after_engine_failure(&url) {
        reopen_url_for_retry(&mut player, url);
        return true;
    }
    false
}

/// The stream host refused the resolved stream of the current page when libmpv
/// opened it: HTTP 403, 410 or 429 on the media URL (an `EndFile` error) or on
/// the separate audio URL (an external file libmpv could not open, which would
/// leave the video playing silent). The shared resolver drops the refused
/// stream from its cache and decides whether to resolve the page again, once
/// per open (#1273); the page then resolves in place, keeping Up Next, the
/// History row and the position. False when the event is about anything else,
/// is stale, or the retry is spent: the usual failure handling applies.
pub(crate) fn retry_refused_stream(
    state: &Rc<RefCell<PlayerState>>,
    engine_path: Option<&str>,
    diagnostic_messages: &[String],
) -> bool {
    let Some(status) = okp_core::playback_failure::mpv_stream_refusal(diagnostic_messages) else {
        return false;
    };
    if engine_path.is_some_and(|path| !current_engine_path_matches(state, path)) {
        return false;
    }
    let url = {
        let state = state.borrow();
        if state.resolved_engine_url.is_none() || state.replay_engine_path.is_some() {
            return false;
        }
        let Some(url) = state.current_url.clone() else {
            return false;
        };
        url
    };
    let mut player = state.borrow_mut();
    if player.url_resolver.fall_back_from_guest(&url) {
        player.resolved_engine_url = None;
        player.media_load_state = network_media::MediaLoadState::Loading;
        player.last_load_diagnostic = None;
        eprintln!(
            "The stream host refused the guest stream (HTTP {status}); handing off to the extractor"
        );
        return true;
    }
    if !player.url_resolver.retry_after_engine_refusal(&url) {
        return false;
    }
    eprintln!("The stream host refused the resolved stream (HTTP {status}); resolving it again");
    reopen_url_for_retry(&mut player, url);
    true
}

/// A demuxer can drain its last buffered packets and report a clean EOF
/// after a network interruption. Do not finish History or advance Up Next.
pub(crate) fn handle_interrupted_eof(
    state: &Rc<RefCell<PlayerState>>,
    path: Option<&str>,
    duration: Option<f64>,
) -> bool {
    use okp_session::url_resolve::VodEnd;
    {
        let player = state.borrow();
        if !player.resolved_playback.is_youtube_vod()
            || player.resolved_engine_url.is_none()
            || player.replay_engine_path.is_some()
        {
            return false;
        }
        if player.media_load_state != network_media::MediaLoadState::Playing {
            return true;
        }
    }
    if path.is_some_and(|p| !current_engine_path_matches(state, p)) {
        return true;
    }
    let mut player = state.borrow_mut();
    let player = &mut *player;
    match player
        .resolved_playback
        .end(&mut player.url_resolver, duration)
    {
        VodEnd::Complete => return false,
        VodEnd::Recovering => {
            player.resolved_engine_url = None;
            player.media_load_state = network_media::MediaLoadState::Loading;
            player.last_load_diagnostic = None;
        }
        VodEnd::Truncated => {
            player.media_load_state = network_media::MediaLoadState::Failed;
            player.last_load_diagnostic = Some(
                okp_core::playback_failure::PlaybackFailureDiagnostic::application(
                    "The YouTube stream ended before the video finished.".to_owned(),
                ),
            );
        }
    }
    true
}

/// Invalidate a cached local target that the engine rejected and immediately retry its
/// original URL. A stale EndFile event for an older path cannot trigger this route.
pub(crate) fn fallback_cached_replay_to_url(
    state: &Rc<RefCell<PlayerState>>,
    ended_path: Option<&str>,
) -> bool {
    let url = {
        let state = state.borrow();
        if state.replay_engine_path.is_none()
            || ended_path.is_some_and(|path| {
                state
                    .replay_engine_path
                    .as_ref()
                    .is_none_or(|active| active.to_string_lossy() != path)
            })
        {
            return false;
        }
        state.current_url.clone()
    };
    let Some(url) = url else {
        return false;
    };
    let private = state.borrow().playlist.is_private();
    {
        let mut state = state.borrow_mut();
        // Keep the physical identity until load_media_url saves outgoing progress;
        // cached media titles must not replace the original page title in History.
        state.replay_cache_pin = None;
        state.replay_cache.reject(&url);
    }
    // A video of the last start keeps its queue and its place.
    if !crate::queue_resume::goes_on_without_copy(state, &url) {
        let looked_up_in_private = names_nothing(&state.borrow());
        open_url_with_intent(
            state,
            split_start_time(&url),
            okp_core::history::HistoryOpenIntent::Automatic,
            !private,
            looked_up_in_private,
        );
    }
    if private {
        // The viewer opened nothing: a queue that a private session played is still one.
        state.borrow_mut().playlist.keep_private();
    }
    true
}

/// The folder Up Next the shell used to build synchronously; kept as the oracle the background
/// listing is checked against.
#[cfg(test)]
pub(crate) fn build_folder_playlist(path: &Path) -> Vec<PlaylistItem> {
    let Some(parent) = path.parent() else {
        return vec![PlaylistItem::Local(path.to_path_buf())];
    };

    let files = media_paths_in_directory(parent);
    if files.is_empty() {
        return vec![PlaylistItem::Local(path.to_path_buf())];
    };

    files.into_iter().map(PlaylistItem::Local).collect()
}

/// The old synchronous folder listing (test oracle for #870 and #1031).
#[cfg(test)]
pub(crate) fn media_paths_in_directory(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    let mut files = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| media_formats::is_folder_media(path))
        .collect::<Vec<_>>();
    files.sort_by(|left, right| {
        let left = left.file_name().and_then(|name| name.to_str());
        let right = right.file_name().and_then(|name| name.to_str());
        okp_core::natural_compare::compare(left, right)
    });
    files
}

pub(crate) fn load_subtitle_path(state: &Rc<RefCell<PlayerState>>, path: PathBuf) -> bool {
    load_subtitle_import(state, subtitle_import::ExternalSubtitleImport::local(path))
}

pub(crate) fn load_subtitle_import(
    state: &Rc<RefCell<PlayerState>>,
    import: subtitle_import::ExternalSubtitleImport,
) -> bool {
    if !is_subtitle_path(import.path()) || !has_loaded_media(state) {
        return false;
    }

    // The engine would still add it to the file before.
    let waits = {
        let state = state.borrow();
        state.mpv.is_some() && state.media_load_state == network_media::MediaLoadState::Loading
    };
    if waits {
        let mut state = state.borrow_mut();
        state.choices.youtube_captions_mut().forget();
        state.pending_subtitles_overruled = false;
        defer_subtitle(&mut state, import);
        return true;
    }

    submit_external_subtitle(&mut state.borrow_mut(), import, true, false)
}

pub(crate) struct DeferredSubtitle {
    file: subtitle_import::ExternalSubtitleImport,
    private: bool,
    private_switches: u64,
}

impl DeferredSubtitle {
    pub(crate) fn path(&self) -> &Path {
        self.file.path()
    }
}

pub(crate) fn defer_subtitle(
    state: &mut PlayerState,
    file: subtitle_import::ExternalSubtitleImport,
) {
    state.pending_subtitles.push(DeferredSubtitle {
        file,
        private: crate::file_choices::in_private(state),
        private_switches: state.private_switches,
    });
}

#[derive(Clone, Copy)]
enum Import {
    New(okp_core::jellyfin::SubtitleOrigin, bool),
    Restore,
    Stored,
}

pub(crate) struct PendingSubtitleCommand {
    import: Import,
    id: u64,
    path: PathBuf,
    title: String,
    language: String,
    private: bool,
    private_switches: u64,
    select: bool,
    selecting: bool,
    submitted: Option<Instant>,
    cancelled: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl PendingSubtitleCommand {
    fn engine_path(&self) -> String {
        self.path.to_str().map_or_else(
            || gtk::gio::File::for_path(&self.path).uri().to_string(),
            str::to_owned,
        )
    }

    fn is_private(&self, state: &PlayerState) -> bool {
        self.private || self.private_switches != state.private_switches
    }
}

/// Only the latest choice can still turn a subtitle on. An older read may finish after it.
pub(crate) fn pending_subtitle_choice(state: &PlayerState) -> Option<(&Path, bool)> {
    let pending = state.subtitle_commands.back()?;
    pending.select.then(|| {
        (
            pending.path.as_path(),
            pending.is_private(state) || matches!(pending.import, Import::New(_, true)),
        )
    })
}

/// A later track, Off or another file wins even when the disk has not answered yet.
pub(crate) fn supersede_subtitle_import(state: &mut PlayerState) {
    if !state.pending_subtitles.is_empty() {
        state.pending_subtitles_overruled = true;
    }
    if let Some(last) = state.subtitle_commands.back_mut() {
        last.select = false;
    }
}

/// Restore the menu without reading any files on the window thread. Submit the selected
/// file last, so a later choice (including Off) can still supersede it while the disk waits.
pub(crate) fn restore_subtitles(
    state: &mut PlayerState,
    files: Vec<PathBuf>,
    first: Option<PathBuf>,
) {
    if !state.subtitle_commands.is_empty() {
        return;
    }
    for file in files {
        if Some(&file) != first.as_ref() {
            submit_subtitle(state, file, false, Import::Restore);
        }
    }
    if let Some(file) = first {
        let select = state.pending_subtitles.is_empty()
            && state
                .pending_launch_tracks
                .as_ref()
                .is_none_or(|tracks| tracks.subtitle.is_none());
        submit_subtitle(state, file, select, Import::Restore);
    }
}

fn submit_external_subtitle(
    state: &mut PlayerState,
    file: subtitle_import::ExternalSubtitleImport,
    select: bool,
    private: bool,
) -> bool {
    use okp_core::jellyfin::SubtitleOrigin;
    let origin = match file.origin() {
        subtitle_import::ExternalSubtitleOrigin::LocalFile => SubtitleOrigin::Added,
        subtitle_import::ExternalSubtitleOrigin::Scribe => SubtitleOrigin::Scribe,
    };
    submit_subtitle(
        state,
        file.into_path(),
        select,
        Import::New(origin, private),
    )
}

pub(crate) fn restore_stored_subtitle(
    state: &mut PlayerState,
    file: okp_core::jellyfin::StoredSubtitle,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
) {
    submit_named_subtitle(
        state,
        file.path,
        file.label,
        file.language,
        false,
        Import::Stored,
        Some(cancelled),
    );
}

pub(crate) fn stored_subtitles_pending(state: &PlayerState) -> bool {
    state
        .subtitle_commands
        .iter()
        .any(|item| matches!(item.import, Import::Stored))
}

fn submit_subtitle(state: &mut PlayerState, path: PathBuf, select: bool, import: Import) -> bool {
    let media = state
        .replay_engine_path
        .as_deref()
        .or(state.current_file.as_deref())
        .or_else(|| state.resolved_engine_url.as_deref().map(Path::new))
        .or_else(|| state.current_url.as_deref().map(Path::new));
    let preferred = crate::mpv_bridge::subtitle_languages(&state.settings).unwrap_or_else(|| {
        crate::mpv_bridge::configured_raw_mpv_options(&state.settings)
            .into_iter()
            .rev()
            .find_map(|(name, value)| name.eq_ignore_ascii_case("slang").then_some(value))
            .unwrap_or_default()
    });
    let (title, language) = okp_core::youtube_captions::named(&path)
        .map(|(title, language)| (title.to_owned(), language))
        .or_else(|| {
            okp_core::subtitle_sidecars::named(media, &path)
                .map(|(title, language)| (title, language.code(&preferred).to_owned()))
        })
        .unwrap_or_default();
    submit_named_subtitle(state, path, title, language, select, import, None)
}

fn submit_named_subtitle(
    state: &mut PlayerState,
    path: PathBuf,
    title: String,
    language: String,
    select: bool,
    import: Import,
    cancelled: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};

    // Screenshots and poster captures have their own ranges of libmpv command IDs.
    static NEXT: AtomicU64 = AtomicU64::new(1 << 63);
    if state.mpv.is_none() {
        return false;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let private = crate::file_choices::in_private(state);
    if select {
        supersede_subtitle_import(state);
        state.choices.youtube_captions_mut().forget();
    }
    state.subtitle_commands.push_back(PendingSubtitleCommand {
        import,
        id,
        path,
        title,
        language,
        private,
        private_switches: state.private_switches,
        select,
        selecting: false,
        submitted: None,
        cancelled,
    });
    start_next_subtitle(state)
}

/// A superseded read can finish in the background: auto adds its track without
/// selecting it. Keep its command ID until the reply, even if later files finish first.
fn start_next_subtitle(state: &mut PlayerState) -> bool {
    while let Some(index) = state
        .subtitle_commands
        .iter()
        .position(|item| item.submitted.is_none())
    {
        if index > 0 {
            let previous = &mut state.subtitle_commands[index - 1];
            if previous.select
                && previous
                    .submitted
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
            {
                return true;
            }
            previous.select = false;
        }
        if matches!(state.subtitle_commands[index].import, Import::Stored)
            && (state.subtitle_commands[index].is_private(state) || state.private_session)
        {
            state.subtitle_commands.remove(index);
            continue;
        }
        let next = &mut state.subtitle_commands[index];
        let Some(mpv) = state.mpv.as_ref() else {
            state.subtitle_commands.clear();
            return false;
        };
        let path = next.engine_path();
        let result = if let Some(id) = imported_track(mpv, &path) {
            if !next.select {
                // A repeated request for a track already in the menu lost to another choice.
                state.subtitle_commands.remove(index);
                continue;
            }
            next.selecting = true;
            mpv.command_async_with_userdata(&["set", "sid", &id.to_string()], next.id)
        } else {
            mpv.import_subtitle_while(
                &path,
                &next.title,
                &next.language,
                next.id,
                next.cancelled.clone(),
            )
        };
        match result {
            Ok(()) => {
                next.submitted = Some(Instant::now());
                return true;
            }
            Err(error) => eprintln!("Could not submit subtitles: {error}"),
        }
        state.subtitle_commands.remove(index);
    }
    false
}

#[cfg(test)]
pub(crate) fn last_subtitle_request(state: &PlayerState) -> u64 {
    state.subtitle_commands.back().unwrap().id
}

fn imported_track(mpv: &Mpv, path: &str) -> Option<i64> {
    mpv.observed_tracks()
        .iter()
        .find(|track| {
            track.kind == TrackKind::Subtitle && track.external_filename.as_deref() == Some(path)
        })
        .map(|track| track.id)
}

pub(crate) fn complete_subtitle_import(
    state: &mut PlayerState,
    request_id: u64,
    error: i32,
) -> Option<bool> {
    let index = state
        .subtitle_commands
        .iter()
        .position(|item| item.id == request_id)?;
    let pending = &mut state.subtitle_commands[index];
    let mut success = error >= 0;
    if success && pending.select && !pending.selecting {
        // The pump publishes the imported track before the reply. Select
        // by ID: a cached sub-add can start another read if the file changes.
        pending.selecting = true;
        let path = pending.engine_path();
        if let Some(mpv) = &state.mpv
            && let Some(id) = imported_track(mpv, &path)
            && mpv
                .command_async_with_userdata(&["set", "sid", &id.to_string()], pending.id)
                .is_ok()
        {
            return None;
        }
        success = false;
    }
    let pending = state.subtitle_commands.remove(index)?;
    if matches!(pending.import, Import::Stored) {
        if !success {
            eprintln!("Could not restore a stored subtitle: libmpv error {error}");
        }
        start_next_subtitle(state);
        return None;
    }
    if success {
        match pending.import {
            Import::New(origin, was_private) => {
                let private = was_private || pending.is_private(state);
                crate::file_choices::keep_external_subtitle(
                    state,
                    &pending.path,
                    origin,
                    &pending.language,
                    private,
                );
                crate::file_choices::subtitle_added(state, &pending.path, private, pending.select);
            }
            Import::Restore if pending.select => {
                crate::file_choices::subtitle_restored(state, &pending.path);
            }
            Import::Restore | Import::Stored => {}
        }
    } else {
        eprintln!("Could not add subtitles: libmpv error {error}");
        // A delay that was asked for while it was read is of what is on.
        let delay = crate::file_choices::subtitle_delay(state);
        if pending.select
            && pending_subtitle_choice(state).is_none()
            && crate::file_choices::delay_is_not_of_what_is_on(state, delay)
        {
            let choice = okp_core::history::Preferences {
                subtitle_delay: Some(delay),
                ..Default::default()
            };
            crate::file_choices::chose(state, choice);
        }
    }
    start_next_subtitle(state);
    Some(success)
}

pub(crate) fn try_pending_subtitles(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    if state
        .subtitle_commands
        .back()
        .is_some_and(|item| item.submitted.is_none())
    {
        start_next_subtitle(&mut state);
    }
    if !has_loaded_media_state(&state) || state.pending_subtitles.is_empty() {
        return;
    }
    match state.media_load_state {
        network_media::MediaLoadState::Loading => return,
        network_media::MediaLoadState::Failed => {
            state.pending_subtitles.clear();
            return;
        }
        _ if state.mpv.is_none() => return,
        _ => {}
    }
    let select = !std::mem::take(&mut state.pending_subtitles_overruled);
    for pending in std::mem::take(&mut state.pending_subtitles) {
        let private = pending.private || pending.private_switches != state.private_switches;
        submit_external_subtitle(&mut state, pending.file, select, private);
    }
}

pub(crate) fn is_media_path(path: &Path) -> bool {
    media_formats::is_media(path)
}

pub(crate) fn is_media_url(url: &str) -> bool {
    media_formats::is_playable_url(Some(url))
}

/// Playlist playback admits both public stream URLs and in-process `okpjellyfin://`
/// direct-play grants, while [`is_media_url`] stays strict for untrusted external URLs.
pub(crate) fn is_playable_playlist_url(url: &str) -> bool {
    is_media_url(url) || okp_core::jellyfin::is_direct_play(url)
}

pub(crate) fn is_subtitle_path(path: &Path) -> bool {
    media_formats::is_subtitle(path)
}

pub(crate) fn is_playlist_path(path: &Path) -> bool {
    okp_session::playlist::is_playlist_file(path)
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    const CLIP: &str = "https://clips.example/cam/C0001.MP4?token=abc";

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    fn clip() -> PlaylistItem {
        PlaylistItem::Url(CLIP.to_owned())
    }

    fn playing_local(
        history: history::HistoryStore,
        items: Vec<PlaylistItem>,
    ) -> Rc<RefCell<PlayerState>> {
        let current = local("/media/current.mkv");
        Rc::new(RefCell::new(PlayerState {
            current_file: Some(PathBuf::from("/media/current.mkv")),
            playlist: test_playlist(items, Some(&current), false),
            media_load_state: network_media::MediaLoadState::Playing,
            history,
            ..PlayerState::default()
        }))
    }

    #[test]
    fn the_choice_waiting_for_submission_is_already_the_one_to_park() {
        let mut state = PlayerState::default();
        let file = Path::new("second.srt");
        state.subtitle_commands.push_back(PendingSubtitleCommand {
            import: Import::New(okp_core::jellyfin::SubtitleOrigin::Added, false),
            id: 2,
            path: file.to_owned(),
            title: String::new(),
            language: String::new(),
            private: false,
            private_switches: state.private_switches,
            select: true,
            selecting: false,
            submitted: None,
            cancelled: None,
        });
        assert_eq!(pending_subtitle_choice(&state), Some((file, false)));
        state.private_switches += 1;
        assert_eq!(pending_subtitle_choice(&state), Some((file, true)));
        supersede_subtitle_import(&mut state);
        assert_eq!(pending_subtitle_choice(&state), None);
    }

    #[test]
    fn timed_url_keeps_one_history_identity_and_respects_launch_position() {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let url = "https://example.test/watch/clip";
        load_media_url(&state, format!("{url}?t=4"));
        assert_eq!(state.borrow().current_url.as_deref(), Some(url));
        assert_eq!(state.borrow().pending_resume.unwrap().target.seconds, 4.0);

        state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
            resume_seconds: Some(8.0),
            ..Default::default()
        });
        load_media_url(&state, format!("{url}#t=10"));
        let state = state.borrow();
        assert_eq!(state.current_url.as_deref(), Some(url));
        assert_eq!(state.pending_resume.unwrap().target.seconds, 8.0);
    }

    #[test]
    fn appended_url_plays_through_the_url_load_path_and_reaches_history() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let state = playing_local(
            history::HistoryStore::open_test(root.path().join("history.json")),
            vec![local("/media/current.mkv")],
        );

        assert_eq!(
            queue_playlist_items(&state, vec![clip()], QueueInsertMode::Append),
            QueueOutcome::Queued(1)
        );
        assert_eq!(
            state.borrow().playlist.list().items(),
            [local("/media/current.mkv"), clip()]
        );
        assert_eq!(
            playlist_item_title(&state.borrow(), &clip()),
            "C0001.MP4",
            "Up Next labels a queued clip by its file name"
        );

        // The current file ends: auto-advance reaches the queued URL.
        assert!(advance_playlist_on_eof(&state));
        {
            let state = state.borrow();
            assert_eq!(state.current_url.as_deref(), Some(CLIP));
            assert!(state.current_file.is_none());
            assert_eq!(state.playlist.list().current(), Some(&clip()));
            assert_eq!(
                state.playlist.list().items(),
                [local("/media/current.mkv"), clip()]
            );
            assert_eq!(
                state.media_load_state,
                network_media::MediaLoadState::Loading
            );
            assert_eq!(
                state.retry_load_source,
                Some(network_media::LoadFailureSource::url(CLIP))
            );
        }

        // The engine reports FileLoaded; the URL open is recorded like any other.
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        history_media_loaded(&state);
        let rows = state.borrow().history.search("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source(), clip());
    }

    /// The engine reports `FileLoaded` for the open source.
    fn engine_loaded(state: &Rc<RefCell<PlayerState>>) {
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        history_media_loaded(state);
    }

    /// What the session history saves when the engine shows the open media playing at `at`
    /// (the periodic progress save).
    fn progress_save(state: &Rc<RefCell<PlayerState>>, at: f64) {
        if !state.borrow().history.follows_loaded() {
            engine_loaded(state);
        }
        let mut state = state.borrow_mut();
        let _ = state.history.refresh(EngineReport {
            status: okp_core::player::PlaybackStatus::Playing,
            time_pos: Some(at),
            duration: Some(600.0),
            ..EngineReport::default()
        });
        state.history.save_progress();
    }

    #[test]
    fn clearing_history_while_a_file_plays_keeps_it_out_until_it_is_opened_again() {
        // #1042: the next progress save used to record the playing file again.
        let root = tempfile::tempdir().expect("temporary history directory");
        let history_path = root.path().join("history.json");
        let path = root.path().join("movie.mkv");
        fs::write(&path, []).expect("test media should be written");
        let source = PlaylistItem::Local(path.clone());
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history_path.clone()),
            ..PlayerState::default()
        }));
        load_media_path(&state, path.clone());
        progress_save(&state, 120.0);
        assert_eq!(state.borrow().history.entry_count(), 1);

        assert_eq!(
            crate::playback::clear_history_state(&mut state.borrow_mut()).ok(),
            Some(1)
        );
        progress_save(&state, 130.0);
        assert_eq!(
            state.borrow().history.entry_count(),
            0,
            "a progress save after Clear must not bring the playing file back"
        );
        state.borrow_mut().history.written();
        assert_eq!(
            history::HistoryStore::open_test(history_path.clone()).entry_count(),
            0
        );

        // Opening the file again is explicit: it records from then on.
        load_media_path(&state, path.clone());
        progress_save(&state, 140.0);
        state.borrow_mut().history.written();
        assert_eq!(
            history::HistoryStore::open_test(history_path).resume_position_for_source(&source),
            Some(140.0)
        );
    }

    #[test]
    fn history_is_cleared_with_the_chosen_subtitles_or_not_at_all() {
        use okp_core::jellyfin::{SubtitleChoices, SubtitleMemory};
        let root = tempfile::tempdir().expect("temporary history directory");
        let path = root.path().join("movie.mkv");
        fs::write(&path, []).expect("test media should be written");
        let chosen = root.path().join("jellyfin-subtitles.json");
        fs::write(&chosen, r#"{"a":{"used":1,"delay":0,"pick":{"off":{}}}}"#).unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        let choices = SubtitleChoices::at(chosen.clone());
        state.borrow_mut().server_film.memory = SubtitleMemory::new(choices);
        load_media_path(&state, path);
        progress_save(&state, 120.0);

        // Another player writes, and does not come to an end.
        let other = fs::File::create(chosen.with_extension("json.lock")).unwrap();
        other.lock().unwrap();
        assert!(crate::playback::clear_history_state(&mut state.borrow_mut()).is_err());
        assert_eq!(state.borrow().history.entry_count(), 1);
        assert!(chosen.exists());
        drop(other);
        let cleared = crate::playback::clear_history_state(&mut state.borrow_mut());
        assert_eq!(cleared.unwrap(), 1);
        assert!(!chosen.exists());
    }

    #[test]
    fn clearing_an_empty_history_while_a_file_plays_keeps_it_out() {
        // The file plays but its first progress save has not happened yet.
        let root = tempfile::tempdir().expect("temporary history directory");
        let path = root.path().join("movie.mkv");
        fs::write(&path, []).expect("test media should be written");
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        load_media_path(&state, path);

        assert_eq!(
            crate::playback::clear_history_state(&mut state.borrow_mut()).ok(),
            Some(0)
        );
        progress_save(&state, 15.0);
        assert_eq!(state.borrow().history.entry_count(), 0);
    }

    #[test]
    fn an_open_restores_remembered_position_and_choices_except_in_a_private_session() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let path = root.path().join("movie.mkv");
        let source = PlaylistItem::Local(path.clone());
        let choices = history::PlaybackPreferences {
            audio_delay: Some(0.25),
            ..history::PlaybackPreferences::default()
        };
        let mut store = history::HistoryStore::open_test(root.path().join("history.json"));
        store.record_source_with_title(
            &source,
            120.0,
            600.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        store.record_source_preferences(&source, choices.clone(), false);
        let state = Rc::new(RefCell::new(PlayerState {
            history: store,
            ..PlayerState::default()
        }));

        remember_loaded_media_source(&state, path.clone());
        assert!(
            state.borrow().pending_preferences.is_none(),
            "remembered choices wait for the media to load"
        );
        engine_loaded(&state);
        {
            let state = state.borrow();
            assert_eq!(
                state.pending_resume.map(|pending| pending.target.seconds),
                Some(120.0)
            );
            assert_eq!(
                state.pending_preferences,
                Some((source.clone(), choices.clone()))
            );
        }

        // Without the Resume playback setting only the position stays behind.
        state.borrow_mut().settings.set_resume_enabled(false);
        remember_loaded_media_source(&state, path.clone());
        assert_eq!(state.borrow().pending_resume, None);
        state.borrow_mut().settings.set_resume_enabled(true);

        crate::playback::set_private_session(&mut state.borrow_mut(), true);
        remember_loaded_media_source(&state, path.clone());
        engine_loaded(&state);
        {
            let state = state.borrow();
            assert!(
                state.pending_resume.is_none(),
                "a private open starts at zero"
            );
            assert!(
                state.pending_preferences.is_none(),
                "a private open applies no remembered choices"
            );
        }
        assert!(state.borrow().history.repeat_choices(&source).is_none());

        crate::playback::set_private_session(&mut state.borrow_mut(), false);
        assert_eq!(
            state.borrow().history.repeat_choices(&source),
            Some(choices)
        );
    }
}

#[cfg(test)]
mod folder_up_next_tests {
    use super::*;
    use okp_session::playlist::FolderReader;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn a_playlist_on_the_command_line_is_read_after_delivery_returns() {
        let root = tempfile::tempdir().unwrap();
        let list = root.path().join("queue.m3u");
        let film = root.path().join("film.mkv");
        std::fs::write(&list, "#EXTM3U\nfilm.mkv\n").unwrap();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let launch = LaunchArgs {
            playlists: vec![list],
            directives: LaunchDirectives {
                resume_seconds: Some(15.0),
                ..LaunchDirectives::default()
            },
            ..LaunchArgs::default()
        };
        assert!(apply_launch_args(&state, &launch));
        assert!(current_history_source(&state.borrow()).is_none());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !poll_playlist(&state).played {
            assert!(Instant::now() < deadline, "the playlist did not open");
            std::thread::sleep(Duration::from_millis(2));
        }
        let state = state.borrow();
        assert_eq!(
            current_history_source(&state),
            Some(PlaylistItem::Local(film))
        );
        assert_eq!(
            state.pending_resume.map(|resume| resume.target.seconds),
            Some(15.0)
        );
    }

    #[test]
    fn a_late_m3u_keeps_extinf_titles_and_its_private_origin() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("queue.m3u");
        std::fs::write(
            &path,
            "#EXTM3U\nfilm.mkv\n#EXTINF:-1,Second\nhttps://example.org/second.mp4\n",
        )
        .unwrap();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        set_private_session(&mut state.borrow_mut(), true);
        let launch = LaunchArgs {
            playlists: vec![path],
            ..LaunchArgs::default()
        };
        assert!(apply_launch_args(&state, &launch));
        assert!(state.borrow().current_file.is_none());
        set_private_session(&mut state.borrow_mut(), false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !poll_playlist(&state).played {
            assert!(Instant::now() < deadline, "the private list never opened");
            std::thread::sleep(Duration::from_millis(2));
        }
        let state = state.borrow();
        assert!(state.playlist.is_private());
        let second = &state.playlist.list().items()[1];
        assert_eq!(
            state.playlist.entry_title(second).as_deref(),
            Some("Second")
        );
    }

    #[test]
    fn a_missing_m3u_still_delivers_launch_subtitles() {
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let launch = LaunchArgs {
            playlists: vec![root.path().join("missing.m3u")],
            subtitles: vec![root.path().join("film.srt")],
            ..LaunchArgs::default()
        };
        assert!(apply_launch_args(&state, &launch));
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.borrow().pending_subtitles.is_empty() && Instant::now() < deadline {
            poll_playlist(&state);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            state
                .borrow()
                .pending_subtitles
                .iter()
                .map(|file| file.path())
                .eq(launch.subtitles.iter())
        );
    }

    #[test]
    fn an_empty_missing_or_older_playlist_does_not_cancel_a_pending_list() {
        for other in ["empty", "missing", "older"] {
            let root = tempfile::tempdir().unwrap();
            let list = root.path().join("first.m3u");
            let next = root.path().join("next.m3u");
            std::fs::write(&list, "first.mkv").unwrap();
            let reader = HeldReader::new(&list);
            let state = Rc::new(RefCell::new(PlayerState::default()));
            state.borrow_mut().m3u_opening.reader =
                SessionPlaylist::with_reader(Arc::new(|| {}), reader.clone());
            let earlier = state.borrow_mut().last_choice.arrives();
            read_m3u_for_open(&state, list, None, Vec::new(), None);
            wait_until_entered(&reader, 1);
            if other != "missing" {
                let text = if other == "older" { "other.mkv" } else { "" };
                std::fs::write(&next, text).unwrap();
            }
            let ask = || read_m3u_for_open(&state, next, None, Vec::new(), None);
            if other == "older" {
                opens_as(&state, earlier, ask);
            } else {
                ask();
            }
            reader.release();
            let deadline = Instant::now() + Duration::from_secs(5);
            while state.borrow().m3u_opening.choice().is_some() {
                assert!(Instant::now() < deadline);
                poll_playlist(&state);
                std::thread::sleep(Duration::from_millis(2));
            }
            let film = root.path().join("first.mkv");
            assert_eq!(state.borrow().current_file, Some(film), "{other}");
        }
    }

    #[test]
    fn a_late_playlist_does_not_replace_a_newer_choice() {
        let root = tempfile::tempdir().unwrap();
        let list = root.path().join("queue.m3u");
        std::fs::write(&list, "#EXTM3U\nfilm.mkv\n").unwrap();
        let reader = HeldReader::new(&list);
        let state = Rc::new(RefCell::new(PlayerState {
            m3u_opening: M3uOpening {
                reader: SessionPlaylist::with_reader(Arc::new(|| {}), reader.clone()),
                ..Default::default()
            },
            ..PlayerState::default()
        }));
        let launch = LaunchArgs {
            playlists: vec![list],
            ..LaunchArgs::default()
        };
        assert!(apply_launch_args(&state, &launch));
        wait_until_entered(&reader, 1);
        assert!(!poll_playlist(&state).played);
        let other = root.path().join("other.mkv");
        load_media_path(&state, other.clone());
        reader.release();
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.borrow().m3u_opening.choice().is_some() {
            assert!(Instant::now() < deadline);
            assert!(!poll_playlist(&state).played);
        }
        assert!(!poll_playlist(&state).played);
        assert_eq!(
            current_history_source(&state.borrow()),
            Some(PlaylistItem::Local(other))
        );
    }

    /// The host filesystem, except that listing `held` waits until the test releases it: a
    /// sleeping network mount, under the test's control.
    struct HeldReader {
        held: PathBuf,
        released: Mutex<bool>,
        wake: Condvar,
        entered: Mutex<usize>,
    }

    impl HeldReader {
        fn new(held: &Path) -> Arc<Self> {
            Arc::new(Self {
                held: held.to_path_buf(),
                released: Mutex::new(false),
                wake: Condvar::new(),
                entered: Mutex::new(0),
            })
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.wake.notify_all();
        }

        fn entered(&self) -> usize {
            *self.entered.lock().unwrap()
        }
    }

    impl FolderReader for HeldReader {
        fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
            if dir == self.held {
                *self.entered.lock().unwrap() += 1;
                let mut released = self.released.lock().unwrap();
                while !*released {
                    released = self.wake.wait(released).unwrap();
                }
            }
            Ok(Box::new(
                std::fs::read_dir(dir)?
                    .filter_map(Result::ok)
                    .map(|entry| entry.path()),
            ))
        }

        fn is_dir(&self, path: &Path) -> bool {
            path.is_dir()
        }

        fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
            if path == self.held {
                *self.entered.lock().unwrap() += 1;
                let released = self.released.lock().unwrap();
                let _ = self
                    .wake
                    .wait_timeout_while(released, Duration::from_secs(10), |done| !*done)
                    .unwrap();
            }
            std::fs::read_to_string(path)
        }
    }

    fn state_reading_through(
        history_root: &Path,
        reader: Arc<dyn FolderReader>,
    ) -> Rc<RefCell<PlayerState>> {
        Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history_root.join("history.json")),
            playlist: SessionPlaylist::with_reader(Arc::new(|| {}), reader),
            ..PlayerState::default()
        }))
    }

    fn folder_with(names: &[&str]) -> tempfile::TempDir {
        let folder = tempfile::tempdir().expect("media folder");
        for name in names {
            std::fs::write(folder.path().join(name), []).expect("media file");
        }
        folder
    }

    /// When a test gives up on a background folder read. A wait ends as soon as
    /// the read is in, so this only has to be far above what a loaded build host
    /// needs for one: sorting 5,000 names in a debug build took over 10 s there.
    const READ_LIMIT: Duration = Duration::from_secs(60);

    /// Runs the shell's poll step until Up Next holds `len` items or the deadline passes.
    fn poll_until_len(state: &Rc<RefCell<PlayerState>>, len: usize) -> Vec<PlaylistItem> {
        let deadline = Instant::now() + READ_LIMIT;
        loop {
            poll_playlist(state);
            let items = state.borrow().playlist.list().items().to_vec();
            if items.len() == len || Instant::now() >= deadline {
                return items;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Opens `path` with the folder listing held, and fails instead of hanging if the open
    /// waits for the listing.
    fn open_while_held(state: &Rc<RefCell<PlayerState>>, reader: &Arc<HeldReader>, path: PathBuf) {
        let watchdog_reader = Arc::clone(reader);
        let opened = Arc::new(Mutex::new(false));
        let watchdog_opened = Arc::clone(&opened);
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            if !*watchdog_opened.lock().unwrap() {
                // Unblock a stuck open so the assertion below can report it.
                watchdog_reader.release();
            }
        });
        let started = Instant::now();
        load_media_path(state, path);
        let took = started.elapsed();
        *opened.lock().unwrap() = true;
        assert!(
            took < Duration::from_secs(2),
            "the open waited {took:?} for the folder listing"
        );
        drop(watchdog);
    }

    #[test]
    fn a_local_open_returns_before_a_slow_folder_listing_and_up_next_fills_after() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&[
            "Episode 10.mkv",
            "Episode 2.mkv",
            "notes.txt",
            "Episode 1.mkv",
        ]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        let opened = folder.path().join("Episode 2.mkv");

        open_while_held(&state, &reader, opened.clone());

        {
            let state = state.borrow();
            assert_eq!(state.current_file.as_deref(), Some(opened.as_path()));
            assert_eq!(
                state.playlist.list().items(),
                [PlaylistItem::Local(opened.clone())],
                "until the folder is listed, Up Next holds only the opened file"
            );
            assert_eq!(state.playlist.list().current_index(), Some(0));
        }
        let deadline = Instant::now() + READ_LIMIT;
        while reader.entered() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(reader.entered(), 1, "the listing runs in the background");
        poll_playlist(&state);
        assert_eq!(
            state.borrow().playlist.list().len(),
            1,
            "the listing is still held"
        );

        reader.release();
        let filled = poll_until_len(&state, 3);
        assert_eq!(filled, build_folder_playlist(&opened));
        assert_eq!(
            filled,
            ["Episode 1.mkv", "Episode 2.mkv", "Episode 10.mkv"]
                .map(|name| PlaylistItem::Local(folder.path().join(name)))
        );
        let state = state.borrow();
        assert_eq!(state.playlist.list().current_index(), Some(1));
        assert_eq!(
            state.playlist.list().current(),
            Some(&PlaylistItem::Local(opened))
        );
    }

    #[test]
    fn a_folder_listing_superseded_by_a_newer_open_is_dropped() {
        let history = tempfile::tempdir().expect("history directory");
        let slow = folder_with(&["0.mkv", "1.mkv", "2.mkv"]);
        let fast = folder_with(&["y.mkv", "x.mkv"]);
        let reader = HeldReader::new(slow.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        open_while_held(&state, &reader, slow.path().join("1.mkv"));
        let newer = fast.path().join("y.mkv");
        load_media_path(&state, newer.clone());
        let filled = poll_until_len(&state, 2);
        assert_eq!(filled, build_folder_playlist(&newer));

        // The older listing finishes after all; nothing of it reaches Up Next.
        reader.release();
        std::thread::sleep(Duration::from_millis(100));
        poll_playlist(&state);
        let state = state.borrow();
        assert_eq!(state.playlist.list().items(), filled);
        assert_eq!(
            state.playlist.list().current(),
            Some(&PlaylistItem::Local(newer))
        );
    }

    #[test]
    fn opening_files_one_after_another_on_a_hung_folder_lists_it_once() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["a.mkv", "b.mkv", "c.mkv"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        for name in ["a.mkv", "b.mkv", "c.mkv"] {
            open_while_held(&state, &reader, folder.path().join(name));
        }
        wait_until_entered(&reader, 1);
        // Time for a second listing to show up, if there is one.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            reader.entered(),
            1,
            "a listing that cannot be stopped is reused, not stacked per open"
        );

        reader.release();
        let latest = folder.path().join("c.mkv");
        let filled = poll_until_len(&state, 3);
        assert_eq!(filled, build_folder_playlist(&latest));
        assert_eq!(
            state.borrow().playlist.list().current(),
            Some(&PlaylistItem::Local(latest))
        );
    }

    #[test]
    fn a_listing_for_a_closed_file_is_dropped() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["a.mkv", "b.mkv"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        open_while_held(&state, &reader, folder.path().join("a.mkv"));
        clear_loaded_media_state(&state);
        reader.release();
        std::thread::sleep(Duration::from_millis(100));
        poll_playlist(&state);
        assert!(state.borrow().playlist.list().is_empty());
    }

    #[test]
    fn a_five_thousand_file_folder_fills_up_next_exactly_as_the_synchronous_listing_did() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = tempfile::tempdir().expect("large media folder");
        for index in (0..5_000).rev() {
            let name = match index % 10 {
                0 => format!("Clip {index}.srt"),
                1 => format!(".Clip {index}.mkv"),
                2 => format!("clip {index}.MP4"),
                _ => format!("Clip {index}.mkv"),
            };
            std::fs::write(folder.path().join(name), []).expect("media file");
        }
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        let opened = folder.path().join("Clip 2503.mkv");
        let expected = build_folder_playlist(&opened);
        assert_eq!(expected.len(), 4_000, "the fixture's media count");

        open_while_held(&state, &reader, opened.clone());
        assert_eq!(state.borrow().playlist.list().len(), 1);

        reader.release();
        let filled = poll_until_len(&state, expected.len());
        assert_eq!(
            filled, expected,
            "ordering and content match the old listing"
        );
        let state = state.borrow();
        assert_eq!(
            state.playlist.list().current(),
            Some(&PlaylistItem::Local(opened.clone()))
        );
        assert_eq!(
            state.playlist.list().current_index(),
            expected
                .iter()
                .position(|item| item == &PlaylistItem::Local(opened.clone()))
        );
    }

    /// What an open left playing: Up Next, its cursor and the current file.
    fn played(
        state: &Rc<RefCell<PlayerState>>,
    ) -> (Vec<PlaylistItem>, Option<usize>, Option<PathBuf>) {
        let state = state.borrow();
        (
            state.playlist.list().items().to_vec(),
            state.playlist.list().current_index(),
            state.current_file.clone(),
        )
    }

    /// What the synchronous chooser open played for `paths`, folder Up Next included.
    fn played_synchronously(
        paths: Vec<PathBuf>,
    ) -> (Vec<PlaylistItem>, Option<usize>, Option<PathBuf>) {
        let history = tempfile::tempdir().expect("history directory");
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history.path().join("history.json")),
            ..PlayerState::default()
        }));
        assert!(load_selected_local_paths_synchronously(&state, paths));
        settle_playlist(&state);
        played(&state)
    }

    /// Opens `paths` the way the chooser does with a folder read held, and fails instead of
    /// hanging if the open waits for the read.
    fn open_selection_while_held(
        state: &Rc<RefCell<PlayerState>>,
        reader: &Arc<HeldReader>,
        paths: Vec<PathBuf>,
    ) {
        let watchdog_reader = Arc::clone(reader);
        let opened = Arc::new(Mutex::new(false));
        let watchdog_opened = Arc::clone(&opened);
        let _watchdog = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            if !*watchdog_opened.lock().unwrap() {
                watchdog_reader.release();
            }
        });
        let started = Instant::now();
        assert!(open_selected_local_paths(state, paths, "nothing"));
        let took = started.elapsed();
        *opened.lock().unwrap() = true;
        assert!(
            took < Duration::from_secs(2),
            "the open waited {took:?} for the folder read"
        );
    }

    fn wait_until_entered(reader: &HeldReader, count: usize) {
        let deadline = Instant::now() + READ_LIMIT;
        while reader.entered() < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            reader.entered(),
            count,
            "the folder read runs in the background"
        );
    }

    #[test]
    fn a_folder_open_returns_while_the_folder_is_read_and_plays_what_the_synchronous_open_did() {
        let history = tempfile::tempdir().expect("history directory");
        let season_two = folder_with(&["E10.mkv", "E2.mkv", "cover.jpg", ".E0.mkv"]);
        let season_one = folder_with(&["E3.mkv", "E1.mkv"]);
        let subtitle = season_one.path().join("E1.srt");
        std::fs::write(&subtitle, []).expect("subtitle");
        let reader = HeldReader::new(season_two.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        let paths = vec![
            season_two.path().to_path_buf(),
            subtitle,
            season_one.path().to_path_buf(),
        ];

        open_selection_while_held(&state, &reader, paths.clone());
        wait_until_entered(&reader, 1);
        assert_eq!(poll_playlist(&state).toast, None);
        assert_eq!(
            state.borrow().current_file,
            None,
            "nothing plays until the folder is read"
        );
        assert!(state.borrow().playlist.list().is_empty());

        reader.release();
        assert_eq!(settle_playlist(&state), None);
        let expected = played_synchronously(paths);
        assert_eq!(played(&state), expected);
        assert_eq!(
            expected.0,
            [
                season_two.path().join("E2.mkv"),
                season_two.path().join("E10.mkv"),
                season_one.path().join("E1.mkv"),
                season_one.path().join("E3.mkv"),
            ]
            .map(PlaylistItem::Local)
        );
        assert_eq!(expected.1, Some(0));
    }

    #[test]
    fn a_five_thousand_file_folder_open_matches_the_synchronous_open() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = tempfile::tempdir().expect("large media folder");
        for index in (0..5_000).rev() {
            let name = match index % 10 {
                0 => format!("Clip {index}.srt"),
                1 => format!(".Clip {index}.mkv"),
                2 => format!("clip {index}.MP4"),
                _ => format!("Clip {index}.mkv"),
            };
            std::fs::write(folder.path().join(name), []).expect("media file");
        }
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        let paths = vec![folder.path().to_path_buf()];

        open_selection_while_held(&state, &reader, paths.clone());
        assert_eq!(state.borrow().current_file, None);

        reader.release();
        assert_eq!(settle_playlist(&state), None);
        let expected = played_synchronously(paths);
        assert_eq!(expected.0.len(), 4_000, "the fixture's media count");
        assert_eq!(
            played(&state),
            expected,
            "ordering and content match the old open"
        );
    }

    /// The folder gives way to an album, and the album is refused.
    #[test]
    fn a_file_that_ended_while_a_dropped_folder_was_read_leads_to_the_next_one() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["E1.mkv"]);
        let playing = folder_with(&["first.mkv", "second.mkv"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        let files = ["first.mkv", "second.mkv"].map(|name| playing.path().join(name));
        let rows = files.iter().cloned().map(PlaylistItem::Local).collect();
        assert!(play_list(&state, rows));
        open_selection_while_held(&state, &reader, vec![folder.path().to_path_buf()]);
        wait_until_entered(&reader, 1);
        assert!(!advance_playlist_on_eof(&state), "the folder may follow");

        choose(&state);
        assert!(poll_playlist(&state).played);
        assert_eq!(state.borrow().current_file, Some(files[1].clone()));
        reader.release();
        settle_playlist(&state);
        assert_eq!(state.borrow().current_file, Some(files[1].clone()));
    }

    #[test]
    fn a_folder_open_keeps_the_current_playback_and_the_end_of_file_waits_for_it() {
        let history = tempfile::tempdir().expect("history directory");
        let playing = folder_with(&["a.mkv", "b.mkv"]);
        let opened = folder_with(&["x.mkv", "y.mkv"]);
        let reader = HeldReader::new(opened.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        let a = playing.path().join("a.mkv");
        assert!(open_selected_local_paths(
            &state,
            vec![a.clone(), playing.path().join("b.mkv")],
            "nothing"
        ));

        open_selection_while_held(&state, &reader, vec![opened.path().to_path_buf()]);
        assert_eq!(state.borrow().current_file.as_deref(), Some(a.as_path()));
        assert!(
            !advance_playlist_on_eof(&state),
            "the end of file waits for the open instead of advancing past it"
        );
        assert_eq!(state.borrow().current_file.as_deref(), Some(a.as_path()));

        reader.release();
        assert_eq!(settle_playlist(&state), None);
        assert_eq!(
            played(&state).0,
            ["x.mkv", "y.mkv"].map(|name| PlaylistItem::Local(opened.path().join(name)))
        );
    }

    #[test]
    fn a_folder_open_superseded_by_a_newer_open_is_dropped() {
        let history = tempfile::tempdir().expect("history directory");
        let slow = folder_with(&["0.mkv", "1.mkv"]);
        let fast = folder_with(&["y.mkv", "x.mkv"]);
        let reader = HeldReader::new(slow.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        open_selection_while_held(&state, &reader, vec![slow.path().to_path_buf()]);
        wait_until_entered(&reader, 1);
        let newer = fast.path().join("y.mkv");
        assert!(open_selected_local_paths(
            &state,
            vec![newer.clone()],
            "nothing"
        ));
        settle_playlist(&state);
        let after_newer = played(&state);

        // The older read finishes after all; nothing of it plays.
        reader.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(poll_playlist(&state).toast, None);
        assert_eq!(played(&state), after_newer);
        assert_eq!(after_newer.2, Some(newer));
    }

    #[test]
    fn a_folder_open_superseded_by_another_kind_of_open_is_dropped() {
        let history = tempfile::tempdir().expect("history directory");
        let slow = folder_with(&["0.mkv", "1.mkv"]);
        let other = folder_with(&["film.mkv"]);
        let reader = HeldReader::new(slow.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        open_selection_while_held(&state, &reader, vec![slow.path().to_path_buf()]);
        // A history entry, a recent file or a link opens a file directly.
        let film = other.path().join("film.mkv");
        load_media_path(&state, film.clone());
        reader.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(poll_playlist(&state).toast, None);
        assert_eq!(played(&state).2, Some(film));
        assert!(!state.borrow().playlist.is_opening());
    }

    #[test]
    fn the_same_folder_opened_again_while_it_is_read_reads_it_once() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["b.mkv", "a.mkv"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        for _ in 0..3 {
            open_selection_while_held(&state, &reader, vec![folder.path().to_path_buf()]);
        }
        // The read runs on its own thread: wait for it to begin, then give a second one time to show.
        wait_until_entered(&reader, 1);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            reader.entered(),
            1,
            "a read that cannot be stopped is reused, not stacked"
        );

        reader.release();
        assert_eq!(settle_playlist(&state), None);
        assert_eq!(
            played(&state).0,
            ["a.mkv", "b.mkv"].map(|name| PlaylistItem::Local(folder.path().join(name)))
        );
    }

    #[test]
    fn a_folder_open_is_dropped_when_playback_is_closed() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["a.mkv"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        open_selection_while_held(&state, &reader, vec![folder.path().to_path_buf()]);
        clear_loaded_media_state(&state);
        reader.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(poll_playlist(&state).toast, None);
        assert_eq!(state.borrow().current_file, None);
        assert!(state.borrow().playlist.list().is_empty());
    }

    #[test]
    fn a_folder_without_media_reports_its_message_once_read() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["notes.txt", "cover.jpg"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);

        assert!(open_selected_local_paths(
            &state,
            vec![folder.path().to_path_buf()],
            "Folder has no playable media"
        ));
        reader.release();
        assert_eq!(
            settle_playlist(&state),
            Some("Folder has no playable media")
        );
        assert_eq!(state.borrow().current_file, None);
        let synchronous = Rc::new(RefCell::new(PlayerState::default()));
        assert!(!load_selected_local_paths_synchronously(
            &synchronous,
            vec![folder.path().to_path_buf()]
        ));
    }

    fn current_name(state: &Rc<RefCell<PlayerState>>) -> Option<String> {
        state
            .borrow()
            .current_file
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
    }

    #[test]
    fn three_files_of_a_folder_advance_in_natural_order_then_return_to_idle() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["Part 10.mkv", "Part 2.mkv", "Part 1.mkv", "notes.txt"]);
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history.path().join("history.json")),
            ..PlayerState::default()
        }));
        load_media_path(&state, folder.path().join("Part 1.mkv"));
        settle_playlist(&state);
        assert_eq!(state.borrow().playlist.list().len(), 3);

        for (expected, index) in [("Part 2.mkv", 1), ("Part 10.mkv", 2)] {
            assert!(advance_playlist_on_eof(&state), "advances to {expected}");
            assert_eq!(current_name(&state).as_deref(), Some(expected));
            assert_eq!(state.borrow().playlist.list().current_index(), Some(index));
            assert_eq!(state.borrow().playlist.list().len(), 3, "Up Next is kept");
        }
        assert!(
            !advance_playlist_on_eof(&state),
            "the last file ends the queue"
        );
        assert_eq!(current_name(&state), None, "back to idle");
        assert!(state.borrow().playlist.list().is_empty());
    }

    #[test]
    fn an_end_of_file_while_the_folder_is_listed_advances_once_it_is_listed() {
        let history = tempfile::tempdir().expect("history directory");
        let folder = folder_with(&["b.mkv", "a.mkv"]);
        let reader = HeldReader::new(folder.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        open_while_held(&state, &reader, folder.path().join("a.mkv"));

        assert!(
            !advance_playlist_on_eof(&state),
            "the end waits for the listing instead of ending a one-item Up Next"
        );
        assert_eq!(current_name(&state).as_deref(), Some("a.mkv"));

        reader.release();
        settle_playlist(&state);
        assert_eq!(current_name(&state).as_deref(), Some("b.mkv"));
        assert_eq!(state.borrow().playlist.list().current_index(), Some(1));
    }

    #[test]
    fn what_is_queued_while_a_folder_open_is_read_follows_the_opened_items() {
        let history = tempfile::tempdir().expect("history directory");
        let playing = folder_with(&["a.mkv", "b.mkv"]);
        let opened = folder_with(&["x.mkv", "y.mkv"]);
        let reader = HeldReader::new(opened.path());
        let state = state_reading_through(history.path(), Arc::clone(&reader) as _);
        assert!(open_selected_local_paths(
            &state,
            vec![playing.path().join("a.mkv"), playing.path().join("b.mkv")],
            "nothing"
        ));
        open_selection_while_held(&state, &reader, vec![opened.path().to_path_buf()]);
        let queued = PlaylistItem::Url("https://clips.example/q.mp4".to_owned());
        assert_eq!(
            queue_playlist_items(&state, vec![queued.clone()], QueueInsertMode::Append),
            QueueOutcome::Queued(1)
        );

        reader.release();
        settle_playlist(&state);
        assert_eq!(
            played(&state).0,
            [
                PlaylistItem::Local(opened.path().join("x.mkv")),
                PlaylistItem::Local(opened.path().join("y.mkv")),
                queued,
            ]
        );
    }

    #[test]
    fn jellyfin_direct_play_urls_stay_out_of_external_url_filter_but_open_with_resume_and_cache() {
        let stream = "okpjellyfin://00000000-0000-0000-0000-000000000001/Jellyfin.mkv";
        assert!(!is_media_url(stream));
        assert!(is_playable_playlist_url(stream));

        let opts = url_load_file_options(stream, Some(42.5));
        assert!(opts.iter().any(|(k, v)| *k == "ytdl" && v == "no"));
        assert!(opts.iter().any(|(k, v)| *k == "start" && v == "42.500"));
        assert!(opts.iter().any(|(k, v)| *k == "cache" && v == "yes"));
        assert!(opts.iter().any(|(k, v)| *k == "cache-on-disk" && v == "no"));
    }
}

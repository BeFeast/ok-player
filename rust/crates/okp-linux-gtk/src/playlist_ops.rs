use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use okp_session::history::OpenRestore;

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
    ended_path: Option<&str>,
    diagnostic_messages: &[String],
) {
    eprintln!("libmpv ended the source with error {error}");
    let diagnostic = okp_core::playback_failure::diagnose_mpv_failure(
        error,
        diagnostic_messages,
        configured_codec_environment(),
    );
    apply_endfile_diagnostic(state, ended_path, diagnostic);
}

pub(crate) fn apply_endfile_eof_diagnostic(
    state: &Rc<RefCell<PlayerState>>,
    ended_path: Option<&str>,
    diagnostic_messages: &[String],
) -> bool {
    let Some(diagnostic) = okp_core::playback_failure::diagnose_mpv_eof(
        diagnostic_messages,
        configured_codec_environment(),
    ) else {
        return false;
    };
    eprintln!("libmpv reached EOF after reporting a codec failure");
    apply_endfile_diagnostic(state, ended_path, diagnostic);
    true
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
/// when the message named a source that has already been superseded - the same
/// staleness rule `EndFile` diagnostics use, so a late warning cannot be
/// reported against media the user opened afterwards.
pub(crate) fn runtime_decoder_notice(
    state: &Rc<RefCell<PlayerState>>,
    warned_path: Option<&str>,
    diagnostic_messages: &[String],
) -> Option<okp_core::playback_failure::PlaybackFailureDiagnostic> {
    let diagnostic = okp_core::playback_failure::diagnose_mpv_runtime(
        diagnostic_messages,
        configured_codec_environment(),
    )?;
    current_load_failure_source(state)?;
    if warned_path.is_some_and(|warned| !current_engine_path_matches(state, warned)) {
        return None;
    }
    eprintln!("libmpv logged a decoder problem; playback continues");
    Some(diagnostic)
}

/// The source the transport surface would arm Retry for right now, or `None`
/// when nothing is loaded.
fn current_load_failure_source(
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
    ended_path: Option<&str>,
    diagnostic: okp_core::playback_failure::PlaybackFailureDiagnostic,
) -> bool {
    let Some(current_source) = current_load_failure_source(state) else {
        eprintln!("ignoring stale EndFile diagnostic after the source was cleared");
        return false;
    };
    let stale = ended_path.is_some_and(|ended| !current_engine_path_matches(state, ended));
    if stale {
        eprintln!(
            "ignoring stale EndFile diagnostic for a superseded source ({})",
            ended_path.unwrap_or_default()
        );
        return false;
    }
    let mut state = state.borrow_mut();
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(current_source);
    state.last_load_diagnostic = Some(diagnostic);
    true
}

pub(crate) fn clear_loaded_media_state(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.set_media_source(None);
    }
    state.current_file = None;
    state.current_url = None;
    // Nothing is open, so no folder listing is wanted any more, nor a chooser or drop open
    // still being read.
    state.folder_scans.cancel();
    state.open_scans.cancel();
    state.pending_open = None;
    state.replay_engine_path = None;
    state.replay_cache_pin = None;
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::NotApplicable;
    state.current_video_dimensions = None;
    advance_source_generation(&mut state);
    state.playlist.clear();
    state.replay_on_reach.clear();
    state.thumbnail_request_key = None;
    state.hover_thumbnail_request_key = None;
    state.chapters_snapshot.clear();
    state.pending_subtitles.clear();
    state.pending_resume = None;
    state.pending_launch_tracks = None;
    state.next_launch_directives = None;
    state.pending_preferences = None;
    state.video_transform.reset();
    state.ab_loop = AbLoopState::default();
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

pub(crate) fn load_media_path(state: &Rc<RefCell<PlayerState>>, path: PathBuf) {
    load_media_path_internal(state, path, true);
}

pub(crate) fn load_media_url(state: &Rc<RefCell<PlayerState>>, url: String) {
    if is_media_url(&url) {
        note_window_open(state);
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
    if !is_media_url(&url) {
        return;
    }

    save_current_progress(state);

    let result = {
        let state = state.borrow();
        load_new_url_source(&state, &url)
    };

    match result {
        Some(Ok(())) => {
            let source = PlaylistItem::Url(url.clone());
            remember_loaded_url(state, url.clone());
            state
                .borrow_mut()
                .history
                .begin_source_open(&source, intent);
            if arm_replay {
                arm_replay_cache_candidate(state, url);
            }
        }
        Some(Err(error)) => {
            eprintln!("Failed to load URL '{url}': {error}");
            set_load_failure(state, url, format!("libmpv error {error}"));
        }
        None => {
            let source = PlaylistItem::Url(url.clone());
            remember_loaded_url(state, url.clone());
            state
                .borrow_mut()
                .history
                .begin_source_open(&source, intent);
            if arm_replay {
                arm_replay_cache_candidate(state, url);
            }
        }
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
    note_window_open(state);

    if state.borrow().private_session || !state.borrow().settings.replay_cache_enabled() {
        load_media_url(state, url);
        return true;
    }

    let selector = configured_url_load_options(&state.borrow().settings, &url)
        .ytdl_format()
        .map(str::to_owned);
    let cached = state
        .borrow_mut()
        .replay_cache
        .acquire(&url, selector.as_deref());
    let Some(cached) = cached else {
        load_media_url(state, url);
        return true;
    };

    save_current_progress(state);
    let path = cached.path.clone();
    let result = {
        let state = state.borrow();
        load_new_source(&state, |mpv| mpv.load_file(&path))
    };
    if matches!(result, Some(Err(_))) {
        drop(cached);
        state
            .borrow_mut()
            .replay_cache
            .reject(&url, selector.as_deref());
        load_media_url(state, url);
        return true;
    }

    let source = PlaylistItem::Url(url.clone());
    remember_loaded_url(state, url.clone());
    {
        let mut state = state.borrow_mut();
        if let Some(mpv) = state.mpv.as_ref() {
            mpv.set_media_source(Some(path.clone()));
        }
        state.replay_engine_path = Some(path);
        state.replay_cache_pin = Some(cached.pin);
        state
            .history
            .begin_source_open(&source, okp_core::history::HistoryOpenIntent::Explicit);
    }
    true
}

pub(crate) fn load_media_path_internal(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    save_previous: bool,
) {
    if !is_media_path(&path) {
        return;
    }
    if save_previous {
        note_window_open(state);
        save_current_progress(state);
    }

    let result = {
        let state = state.borrow();
        load_new_source(&state, |mpv| mpv.load_file(&path))
    };

    match result {
        Some(Ok(())) => {
            let source = PlaylistItem::Local(path.clone());
            remember_loaded_media(state, path);
            state
                .borrow_mut()
                .history
                .begin_source_open(&source, okp_core::history::HistoryOpenIntent::Explicit);
        }
        Some(Err(error)) => {
            eprintln!("Failed to load media '{}': {error}", path.display());
            set_local_load_failure(state, path, format!("libmpv error {error}"));
        }
        None => {
            let source = PlaylistItem::Local(path.clone());
            remember_loaded_media(state, path);
            state
                .borrow_mut()
                .history
                .begin_source_open(&source, okp_core::history::HistoryOpenIntent::Explicit);
        }
    }
}

/// Remember a fresh local open. Listing the file's folder can stall on a sleeping network mount
/// or a folder of thousands of entries, so it never runs here on the UI thread: the file plays at
/// once with itself as the only Up Next item, and [`apply_pending_folder_scan`] folds the rest of
/// the folder in when the background listing finishes (#870).
pub(crate) fn remember_loaded_media(state: &Rc<RefCell<PlayerState>>, path: PathBuf) {
    remember_loaded_media_with_playlist(
        state,
        path.clone(),
        vec![PlaylistItem::Local(path.clone())],
    );
    let mut state = state.borrow_mut();
    state.folder_scan_generation = state.source_generation;
    state.folder_scans.start(path);
}

/// Fold a finished folder listing into Up Next, keeping the current item where the user is and
/// anything queued while the folder was listed. A listing for a source that has since been
/// replaced or closed is dropped: the generation check is what guarantees that, whether or not
/// the listing was cancelled.
pub(crate) fn apply_pending_folder_scan(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    let Some(scanned) = state.folder_scans.take_finished() else {
        return;
    };
    if state.folder_scan_generation != state.source_generation
        || state.current_file.as_deref() != Some(scanned.file.as_path())
    {
        return;
    }
    let items = playable_items(scanned.merged_with(state.playlist.items()));
    let current = state
        .playlist
        .current()
        .cloned()
        .unwrap_or_else(|| PlaylistItem::Local(scanned.file.clone()));
    state.playlist.reset(items, &current);
}

/// Tests that open a local file and then navigate its folder: let the background listing land
/// in Up Next the way the shell's poll would.
#[cfg(test)]
pub(crate) fn settle_folder_up_next(state: &Rc<RefCell<PlayerState>>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while state.borrow().folder_scans.is_scanning() && std::time::Instant::now() < deadline {
        apply_pending_folder_scan(state);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    apply_pending_folder_scan(state);
}

fn playable_items(playlist: Vec<PlaylistItem>) -> Vec<PlaylistItem> {
    playlist
        .into_iter()
        .filter(|item| match item {
            PlaylistItem::Local(path) => is_media_path(path),
            PlaylistItem::Url(url) => is_media_url(url),
        })
        .collect()
}

pub(crate) fn load_media_path_with_playlist(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    playlist: Vec<PlaylistItem>,
    save_previous: bool,
) -> bool {
    if !is_media_path(&path) {
        return false;
    }
    if save_previous {
        save_current_progress(state);
    }

    let result = {
        let state = state.borrow();
        load_new_source(&state, |mpv| mpv.load_file(&path))
    };

    match result {
        Some(Ok(())) => {
            remember_loaded_media_with_playlist(state, path, playlist);
            true
        }
        Some(Err(error)) => {
            eprintln!("Failed to load media '{}': {error}", path.display());
            set_local_load_failure(state, path, format!("libmpv error {error}"));
            false
        }
        None => {
            remember_loaded_media_with_playlist(state, path, playlist);
            true
        }
    }
}

pub(crate) fn remember_loaded_media_with_playlist(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    playlist: Vec<PlaylistItem>,
) {
    let mut playlist = playable_items(playlist);
    if !playlist
        .iter()
        .any(|item| matches!(item, PlaylistItem::Local(item_path) if item_path == &path))
    {
        playlist.insert(0, PlaylistItem::Local(path.clone()));
    }
    let retry_source = network_media::LoadFailureSource::local(path.clone());
    let preferences_source = PlaylistItem::Local(path.clone());
    let nfo_path = path.clone();
    let mut state = state.borrow_mut();
    advance_source_generation(&mut state);
    let directives = state.next_launch_directives.take().unwrap_or_default();
    let OpenRestore {
        resume_from: remembered_resume,
        choices: preferences,
    } = state.history.restore_for_open(
        &preferences_source,
        state.private_session,
        state.settings.resume_enabled(),
    );
    reset_video_transform_for_new_media(&mut state);
    state.ab_loop = AbLoopState::default();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.set_media_source(Some(path.clone()));
    }
    let current = PlaylistItem::Local(path.clone());
    state.current_file = Some(path);
    state.current_url = None;
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::Pending;
    state
        .nfo_title_jobs
        .resolve(state.source_generation, nfo_path);
    forget_replay_on_reach_outside(&mut state.replay_on_reach, &playlist);
    state.playlist.reset(playlist, &current);
    state.thumbnail_request_key = None;
    state.hover_thumbnail_request_key = None;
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
    state.pending_preferences = preferences.map(|preferences| (preferences_source, preferences));
    // A local file is also loading until `FileLoaded` fires (near-instant on a local
    // disk, but the surface is shared with network sources for consistency).
    state.media_load_state = network_media::MediaLoadState::Loading;
    state.retry_load_source = Some(retry_source);
    state.last_load_diagnostic = None;
}

pub(crate) fn remember_loaded_url(state: &Rc<RefCell<PlayerState>>, url: String) {
    remember_loaded_url_with_playlist(state, url.clone(), vec![PlaylistItem::Url(url)]);
}

pub(crate) fn load_media_url_with_playlist(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    playlist: Vec<PlaylistItem>,
    save_previous: bool,
) -> bool {
    if !is_media_url(&url) {
        return false;
    }
    if save_previous {
        save_current_progress(state);
    }

    let result = {
        let state = state.borrow();
        load_new_url_source(&state, &url)
    };

    match result {
        Some(Ok(())) => {
            remember_loaded_url_with_playlist(state, url, playlist);
            true
        }
        Some(Err(error)) => {
            eprintln!("Failed to load URL '{url}': {error}");
            set_load_failure(state, url, format!("libmpv error {error}"));
            false
        }
        None => {
            remember_loaded_url_with_playlist(state, url, playlist);
            true
        }
    }
}

fn load_new_source(
    state: &PlayerState,
    load: impl FnOnce(&Mpv) -> Result<(), okp_mpv::MpvError>,
) -> Option<Result<(), okp_mpv::MpvError>> {
    let mpv = state.mpv.as_ref()?;
    Some(load_new_source_with_global_subtitle_scale(
        mpv,
        state.settings.subtitle_scale(),
        load,
    ))
}

fn load_new_url_source(state: &PlayerState, url: &str) -> Option<Result<(), okp_mpv::MpvError>> {
    let mpv = state.mpv.as_ref()?;
    let options = configured_url_load_options(&state.settings, url);
    Some(load_new_source_with_global_subtitle_scale(
        mpv,
        state.settings.subtitle_scale(),
        |mpv| mpv.load_url_with_ytdl_format(url, options.ytdl_format()),
    ))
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

pub(crate) fn load_new_source_with_global_subtitle_scale(
    mpv: &Mpv,
    global_scale: f64,
    load: impl FnOnce(&Mpv) -> Result<(), okp_mpv::MpvError>,
) -> Result<(), okp_mpv::MpvError> {
    if let Err(error) = mpv.set_subtitle_scale(global_scale) {
        eprintln!("Failed to reset subtitle size for new media: {error}");
    }
    load(mpv)
}

pub(crate) fn remember_loaded_url_with_playlist(
    state: &Rc<RefCell<PlayerState>>,
    url: String,
    playlist: Vec<PlaylistItem>,
) {
    let mut playlist = playable_items(playlist);
    if !playlist
        .iter()
        .any(|item| matches!(item, PlaylistItem::Url(item_url) if item_url == &url))
    {
        playlist.insert(0, PlaylistItem::Url(url.clone()));
    }

    let source = PlaylistItem::Url(url.clone());
    let mut state = state.borrow_mut();
    // A URL replaced the local file: its folder listing is moot.
    state.folder_scans.cancel();
    advance_source_generation(&mut state);
    let directives = state.next_launch_directives.take().unwrap_or_default();
    let OpenRestore {
        resume_from: remembered_resume,
        choices: preferences,
    } = state.history.restore_for_open(
        &source,
        state.private_session,
        state.settings.resume_enabled(),
    );
    reset_video_transform_for_new_media(&mut state);
    state.ab_loop = AbLoopState::default();
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.set_media_source(None);
    }
    let current = source.clone();
    state.current_file = None;
    state.current_url = Some(url);
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::NotApplicable;
    forget_replay_on_reach_outside(&mut state.replay_on_reach, &playlist);
    state.playlist.reset(playlist, &current);
    state.thumbnail_request_key = None;
    state.hover_thumbnail_request_key = None;
    state.chapters_snapshot.clear();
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
    state.pending_preferences = preferences.map(|preferences| (source, preferences));
    // A network source is now handed to the engine — show the loading surface until
    // the `FileLoaded` lifecycle event fires (or a failure is reported).
    state.media_load_state = network_media::MediaLoadState::Loading;
    state.retry_load_source = state
        .current_url
        .clone()
        .map(network_media::LoadFailureSource::url);
    state.last_load_diagnostic = None;
}

/// Count an open the user made in the window: the file chooser, a drop, Open URL, History, Up
/// Next and playlist navigation, Retry. An `ok-player:` link that arrived before it never
/// replaces what plays (#849). Opens the launch queue applies are not counted.
pub(crate) fn note_window_open(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    if !state.applying_launch {
        state.window_open_serial = state.window_open_serial.wrapping_add(1);
    }
}

/// Run `apply` as the launch queue applying a request: the opens it makes are not the user's
/// own, so they never make a waiting link stand down.
pub(crate) fn while_applying_launch<R>(
    state: &Rc<RefCell<PlayerState>>,
    apply: impl FnOnce() -> R,
) -> R {
    let previous = std::mem::replace(&mut state.borrow_mut().applying_launch, true);
    let result = apply();
    state.borrow_mut().applying_launch = previous;
    result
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

fn arm_replay_cache_candidate(state: &Rc<RefCell<PlayerState>>, url: String) {
    let mut state = state.borrow_mut();
    let generation = state.source_generation;
    let enabled = state.settings.replay_cache_enabled();
    let format_selector = configured_url_load_options(&state.settings, &url)
        .ytdl_format()
        .map(str::to_owned);
    let private_session = state.private_session;
    state
        .replay_cache
        .offer_stream(url, generation, enabled, private_session, format_selector);
}

pub(crate) fn load_playlist_item_with_playlist(
    state: &Rc<RefCell<PlayerState>>,
    item: PlaylistItem,
    playlist: Vec<PlaylistItem>,
    save_previous: bool,
) -> bool {
    // Saving the previous item marks a user-driven selection (see below), or a launch the queue
    // applies, which `note_window_open` does not count. EOF auto-advance passes `false`.
    let playable = match &item {
        PlaylistItem::Local(path) => is_media_path(path),
        PlaylistItem::Url(url) => is_media_url(url),
    };
    if save_previous && playable {
        note_window_open(state);
    }
    let source = item.clone();
    let loaded = match item {
        PlaylistItem::Local(path) => {
            load_media_path_with_playlist(state, path, playlist, save_previous)
        }
        PlaylistItem::Url(url) => {
            let loaded = load_media_url_with_playlist(state, url.clone(), playlist, save_previous);
            // A page URL an `ok-player:` link queued arms the replay cache when it is reached,
            // exactly as it would have had the link opened it.
            if loaded && state.borrow().replay_on_reach.contains(&url) {
                arm_replay_cache_candidate(state, url);
            }
            loaded
        }
    };
    // All current callers that save the previous item are user-driven selections. EOF passes
    // `false`, so repeat/auto-advance never releases a per-session History removal guard.
    if loaded && save_previous {
        state
            .borrow_mut()
            .history
            .begin_source_open(&source, okp_core::history::HistoryOpenIntent::Explicit);
    }
    loaded
}

pub(crate) fn load_m3u_playlist(
    state: &Rc<RefCell<PlayerState>>,
    path: &Path,
    status_toast: &StatusToast,
) -> bool {
    let playlist = match read_m3u_playlist_items(path) {
        Ok(playlist) => playlist,
        Err(M3uPlaylistReadError::NotPlaylist) => {
            status_toast.show("Choose an M3U playlist");
            return false;
        }
        Err(M3uPlaylistReadError::ReadFailed) => {
            status_toast.show("Could not read playlist");
            return false;
        }
        Err(M3uPlaylistReadError::Empty) => {
            status_toast.show("Playlist has no playable media");
            return false;
        }
    };

    let count = playlist.len();
    if let Some(first_item) = playlist.first().cloned()
        && load_playlist_item_with_playlist(state, first_item, playlist, true)
    {
        status_toast.show(&format!("Playlist opened: {count} item{}", plural_s(count)));
        return true;
    }

    status_toast.show("Could not open playlist media");
    false
}

pub(crate) fn load_m3u_playlist_silent(state: &Rc<RefCell<PlayerState>>, path: &Path) -> bool {
    let Ok(playlist) = read_m3u_playlist_items(path) else {
        return false;
    };

    let Some(first_item) = playlist.first().cloned() else {
        return false;
    };
    load_playlist_item_with_playlist(state, first_item, playlist, true)
}

pub(crate) fn read_m3u_playlist_items(
    path: &Path,
) -> Result<Vec<PlaylistItem>, M3uPlaylistReadError> {
    if !is_playlist_path(path) {
        return Err(M3uPlaylistReadError::NotPlaylist);
    }

    let text = fs::read_to_string(path).map_err(|_| M3uPlaylistReadError::ReadFailed)?;
    let entries = m3u::parse(&text, path.parent());
    let playlist = playlist_items_from_m3u_entries(&entries);
    if playlist.is_empty() {
        Err(M3uPlaylistReadError::Empty)
    } else {
        Ok(playlist)
    }
}

pub(crate) fn save_m3u_playlist(
    state: &Rc<RefCell<PlayerState>>,
    path: PathBuf,
    status_toast: &StatusToast,
) -> bool {
    let items = state.borrow().playlist.items().to_vec();
    match m3u::save_items(path.clone(), &items) {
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

/// What a queue request did, for the caller to put into words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueRequestOutcome {
    /// This many new entries are in Up Next.
    Queued(usize),
    /// None of the requested entries may join the queue (see [`PlaylistItem::is_queueable`]).
    NothingQueueable,
    /// No media is loaded, so there is no queue to insert into.
    NothingLoaded,
    /// Every requested entry is already playing or already queued.
    AlreadyQueued,
}

/// Queue local media files and http(s) URLs around the loaded media per `mode`.
///
/// Entries that are not [`PlaylistItem::is_queueable`] are dropped first, as are repeats
/// within the request: a local path without a media extension (the local load path refuses
/// it) and any URL that is not a credential-free http(s) URL with a host. Other schemes stay
/// out even when the URL load path would hand them to the engine, so a queued `edl://`,
/// `lavfi://` or `ok-player://` string never reaches `loadfile` on advance. What remains plays
/// through [`load_playlist_item_with_playlist`] when it is reached.
pub(crate) fn queue_playlist_items(
    state: &Rc<RefCell<PlayerState>>,
    items: Vec<PlaylistItem>,
    mode: QueueInsertMode,
) -> QueueRequestOutcome {
    let mut additions = Vec::new();
    for item in items {
        if item.is_queueable() && !additions.contains(&item) {
            additions.push(item);
        }
    }
    if additions.is_empty() {
        return QueueRequestOutcome::NothingQueueable;
    }

    let mut state = state.borrow_mut();
    let current_file = state.current_file.clone();
    let current_url = state.current_url.clone();
    if current_file.is_none() && current_url.is_none() {
        return QueueRequestOutcome::NothingLoaded;
    }
    match state.playlist.queue_insert(
        current_file.as_deref(),
        current_url.as_deref(),
        additions,
        mode,
    ) {
        Some(count) => QueueRequestOutcome::Queued(count),
        None => QueueRequestOutcome::AlreadyQueued,
    }
}

pub(crate) fn queue_media_paths(
    state: &Rc<RefCell<PlayerState>>,
    paths: Vec<PathBuf>,
    mode: QueueInsertMode,
    status_toast: &StatusToast,
) -> bool {
    let items = paths.into_iter().map(PlaylistItem::Local).collect();
    let count = match queue_playlist_items(state, items, mode) {
        QueueRequestOutcome::Queued(count) => count,
        QueueRequestOutcome::NothingQueueable => {
            status_toast.show("Choose media files");
            return false;
        }
        QueueRequestOutcome::NothingLoaded => {
            status_toast.show("Open local media first");
            return false;
        }
        QueueRequestOutcome::AlreadyQueued => {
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

pub(crate) fn playlist_items_from_m3u_entries(entries: &[String]) -> Vec<PlaylistItem> {
    entries
        .iter()
        .filter_map(|entry| PlaylistItem::from_m3u_entry(entry))
        .collect()
}

pub(crate) fn playlist_save_path(path: PathBuf) -> PathBuf {
    m3u::normalize_save_path(path)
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

pub(crate) fn navigate_playlist(state: &Rc<RefCell<PlayerState>>, direction: isize) -> bool {
    let (index, item, playlist) = {
        let state = state.borrow();
        let Some(index) = state.playlist.peek_wrapping_index(direction) else {
            return false;
        };
        let Some(item) = state.playlist.get(index).cloned() else {
            return false;
        };
        (index, item, state.playlist.items().to_vec())
    };

    if !load_playlist_item_with_playlist(state, item, playlist, true) {
        return false; // load rejected → the cursor stays on the playing item
    }
    state.borrow_mut().playlist.set_current_index(index);
    true
}

pub(crate) fn jump_playlist_index(state: &Rc<RefCell<PlayerState>>, index: usize) -> bool {
    let (item, playlist) = {
        let state = state.borrow();
        let Some(item) = state.playlist.get(index).cloned() else {
            return false;
        };
        (item, state.playlist.items().to_vec())
    };

    if !load_playlist_item_with_playlist(state, item, playlist, true) {
        return false; // load rejected → the cursor stays on the playing item
    }
    // Committed by index after the reset inside the load, which re-finds by equality and would
    // otherwise leave the cursor on the first occurrence of a repeated entry.
    state.borrow_mut().playlist.set_current_index(index);
    true
}

pub(crate) fn advance_playlist_on_eof(state: &Rc<RefCell<PlayerState>>) -> bool {
    // A chooser or drop open is being read: it plays next, so the end of this file must not
    // advance (which would supersede the open) or return to idle meanwhile (#1031).
    if open_scan_pending(&state.borrow()) {
        return false;
    }
    let (repeat_mode, target, playlist) = {
        let state = state.borrow();
        (
            state.playlist.repeat(),
            state.playlist.auto_advance_target_index(),
            state.playlist.items().to_vec(),
        )
    };

    if repeat_mode == RepeatMode::One {
        return restart_current_file(state);
    }

    let Some(index) = target else {
        // okp-core has resolved this EOF to no follow-up item (auto-advance is
        // disabled, or the queue ended without Repeat=All). Retire the ended
        // source so the shell projects the canonical idle/welcome surface.
        clear_loaded_media_state(state);
        return false;
    };
    let Some(next_item) = playlist.get(index).cloned() else {
        return false;
    };

    if !load_playlist_item_with_playlist(state, next_item, playlist, false) {
        return false; // load rejected → the cursor stays on the playing item
    }
    state.borrow_mut().playlist.set_current_index(index);
    true
}

pub(crate) fn move_playlist_item(state: &Rc<RefCell<PlayerState>>, from: usize, to: usize) -> bool {
    state.borrow_mut().playlist.reorder(from, to)
}

pub(crate) fn play_playlist_item_next(state: &Rc<RefCell<PlayerState>>, index: usize) -> bool {
    state.borrow_mut().playlist.play_next(index)
}

pub(crate) fn remove_playlist_item(state: &Rc<RefCell<PlayerState>>, index: usize) -> bool {
    state.borrow_mut().playlist.remove(index)
}

pub(crate) fn clear_playlist_queue(state: &Rc<RefCell<PlayerState>>) -> bool {
    state.borrow_mut().playlist.clear_queue()
}

pub(crate) fn restart_current_file(state: &Rc<RefCell<PlayerState>>) -> bool {
    let path = {
        let state = state.borrow();
        let Some(path) = state.current_file.clone() else {
            return false;
        };
        let Some(mpv) = state.mpv.as_ref() else {
            return false;
        };
        if let Err(error) = mpv.load_file(&path) {
            eprintln!("Failed to repeat '{}': {error}", path.display());
            return false;
        }
        path
    };

    let preferences = restart_current_file_preferences(state, &path);
    let mut state = state.borrow_mut();
    state.pending_resume = None;
    state.pending_preferences =
        preferences.map(|preferences| (PlaylistItem::Local(path), preferences));
    true
}

/// The remembered choices a repeat of `path` re-applies: as for any open, none in a
/// private session. A repeat starts at zero, so no position is restored.
fn restart_current_file_preferences(
    state: &Rc<RefCell<PlayerState>>,
    path: &Path,
) -> Option<history::PlaybackPreferences> {
    let state = state.borrow();
    state
        .history
        .restore_for_open(
            &PlaylistItem::Local(path.to_path_buf()),
            state.private_session,
            false,
        )
        .choices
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

pub(crate) fn try_pending_resume(state: &Rc<RefCell<PlayerState>>, duration: f64) {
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

    let Some(target) = pending.target.seek_position(duration) else {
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

    let state = state.borrow();
    let Some(mpv) = state.mpv.as_ref() else {
        return;
    };
    if let Some(selection) = pending.audio {
        let id = track_selection_id(selection);
        if let Err(error) = mpv.select_audio(id) {
            eprintln!("Failed to apply launch audio track hint: {error}");
        }
    }
    if let Some(selection) = pending.subtitle {
        let id = track_selection_id(selection);
        if let Err(error) = mpv.select_subtitle(id) {
            eprintln!("Failed to apply launch subtitle track hint: {error}");
        }
    }
}

fn track_selection_id(selection: launch_args::TrackSelection) -> Option<i64> {
    match selection {
        launch_args::TrackSelection::Off => None,
        launch_args::TrackSelection::Id(id) => Some(i64::from(id)),
    }
}

fn advance_source_generation(state: &mut PlayerState) {
    state.replay_engine_path = None;
    state.replay_cache_pin = None;
    state.replay_cache.source_changed();
    state.url_history_load_confirmed = false;
    state.source_generation = state.source_generation.wrapping_add(1);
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

    let (result, video_available) = {
        let state = state.borrow();
        let video_available = state
            .mpv
            .as_ref()
            .and_then(Mpv::observed_video_dimensions)
            .is_some();
        (
            state
                .mpv
                .as_ref()
                .map(|mpv| apply_playback_preferences(mpv, &preferences, video_available)),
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

pub(crate) fn apply_playback_preferences(
    mpv: &Mpv,
    preferences: &history::PlaybackPreferences,
    video_available: bool,
) -> Result<(), okp_mpv::MpvError> {
    let tracks = mpv.observed_tracks();

    if let Some(enabled) = preferences.audio_enabled {
        if !enabled {
            mpv.select_audio(None)?;
        } else if let Some(track_id) = preferences.audio_track_id
            && tracks
                .iter()
                .any(|track| track.kind == TrackKind::Audio && track.id == track_id)
        {
            mpv.select_audio(Some(track_id))?;
        }
    }

    if let Some(enabled) = preferences.subtitle_enabled {
        if !enabled {
            mpv.select_subtitle(None)?;
        } else if let Some(track_id) = preferences.subtitle_track_id
            && tracks
                .iter()
                .any(|track| track.kind == TrackKind::Subtitle && track.id == track_id)
        {
            mpv.select_subtitle(Some(track_id))?;
        }
    }

    if let Some(enabled) = preferences.secondary_subtitle_enabled {
        if !enabled {
            mpv.select_secondary_subtitle(None)?;
        } else if let Some(track_id) = preferences.secondary_subtitle_track_id
            && tracks
                .iter()
                .any(|track| track.kind == TrackKind::Subtitle && track.id == track_id)
        {
            mpv.select_secondary_subtitle(Some(track_id))?;
        }
    }

    if let Some(delay) = preferences.subtitle_delay.and_then(finite_option) {
        mpv.set_subtitle_delay(delay)?;
    }
    if let Some(scale) = preferences.subtitle_scale.and_then(finite_option) {
        mpv.set_subtitle_scale(scale)?;
    }
    if let Some(delay) = preferences.audio_delay.and_then(finite_option) {
        mpv.set_audio_delay(delay)?;
    }
    if let Some(speed) = preferences.speed.and_then(finite_option) {
        mpv.set_speed(speed)?;
    }
    if video_available && let Some(geometry) = preferences.video_geometry {
        apply_video_geometry_to_mpv(mpv, geometry)?;
    }

    Ok(())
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
    let snapshot = {
        let state = state.borrow();
        let Some(source) = current_history_source(&state) else {
            return;
        };
        let Some(preferences) = state.mpv.as_ref().map(read_current_playback_preferences) else {
            return;
        };
        let preferences = playback_preferences_with_overrides(
            preferences,
            subtitle_delay_override,
            subtitle_scale_override,
            audio_delay_override,
        );

        (source, preferences, state.private_session)
    };

    let (source, preferences, private_session) = snapshot;
    let mut state = state.borrow_mut();
    state
        .history
        .record_source_preferences(&source, preferences, private_session);
    if let Err(error) = state.history.save() {
        eprintln!("Failed to save playback preferences: {error}");
    }
}

pub(crate) fn save_current_video_geometry(
    state: &Rc<RefCell<PlayerState>>,
    geometry: VideoGeometry,
) {
    let (source, private_session) = {
        let state = state.borrow();
        let Some(source) = current_history_source(&state) else {
            return;
        };
        (source, state.private_session)
    };

    let mut state = state.borrow_mut();
    state.history.record_source_preferences(
        &source,
        history::PlaybackPreferences {
            video_geometry: Some(geometry.normalized()),
            ..history::PlaybackPreferences::default()
        },
        private_session,
    );
    if let Err(error) = state.history.save() {
        eprintln!("Failed to save video geometry: {error}");
    }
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

pub(crate) fn read_current_playback_preferences(mpv: &Mpv) -> history::PlaybackPreferences {
    let tracks = mpv.observed_tracks();
    let selected_audio = tracks
        .iter()
        .find(|track| track.kind == TrackKind::Audio && track.selected);
    let selected_subtitle = tracks
        .iter()
        .find(|track| track.kind == TrackKind::Subtitle && track.selected);
    let secondary_subtitle_id = mpv.observed_secondary_subtitle_id().filter(|id| {
        tracks
            .iter()
            .any(|track| track.kind == TrackKind::Subtitle && track.id == *id)
    });
    let has_audio_tracks = tracks.iter().any(|track| track.kind == TrackKind::Audio);
    let has_subtitle_tracks = tracks.iter().any(|track| track.kind == TrackKind::Subtitle);

    history::PlaybackPreferences {
        audio_enabled: has_audio_tracks.then_some(selected_audio.is_some()),
        audio_track_id: selected_audio.map(|track| track.id),
        subtitle_enabled: has_subtitle_tracks.then_some(selected_subtitle.is_some()),
        subtitle_track_id: selected_subtitle.map(|track| track.id),
        secondary_subtitle_enabled: has_subtitle_tracks.then_some(secondary_subtitle_id.is_some()),
        secondary_subtitle_track_id: secondary_subtitle_id,
        subtitle_delay: finite_option(mpv.observed_subtitle_delay()),
        subtitle_scale: finite_option(mpv.observed_subtitle_scale()),
        audio_delay: finite_option(mpv.observed_audio_delay()),
        speed: finite_option(mpv.observed_speed()),
        // Volume stays global on Linux; a per-file volume another shell recorded is
        // left as it is by the merge.
        volume: None,
        video_geometry: None,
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

/// Save where the current media is, with its per-file choices. A sample never marks the
/// media finished: end of file is recorded by [`finish_current_progress`] alone (#766).
pub(crate) fn save_current_progress(state: &Rc<RefCell<PlayerState>>) {
    let snapshot = {
        let state = state.borrow();
        let Some(source) = current_history_source(&state) else {
            return;
        };
        if !network_media::history_progress_is_eligible(
            matches!(source, PlaylistItem::Url(_)),
            state.url_history_load_confirmed,
        ) {
            return;
        }
        let Some(playback) = state.mpv.as_ref().map(|mpv| mpv.observed_playback_state()) else {
            return;
        };
        let preferences = state
            .mpv
            .as_ref()
            .map(read_current_playback_preferences)
            .unwrap_or_default();

        let title_update = match &source {
            PlaylistItem::Url(_) if state.replay_engine_path.is_some() => {
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve
            }
            PlaylistItem::Url(_) => {
                let title = current_media_title(&state);
                if title.trim().is_empty() {
                    okp_core::nfo_metadata::HistoryTitleUpdate::Preserve
                } else {
                    okp_core::nfo_metadata::HistoryTitleUpdate::Set(title)
                }
            }
            PlaylistItem::Local(_) => state
                .current_nfo_title
                .history_update(state.private_session),
        };

        (
            state.private_session,
            source,
            playback,
            preferences,
            title_update,
        )
    };

    let (private_session, source, playback, preferences, title_update) = snapshot;
    record_progress_sample(
        &mut state.borrow_mut(),
        &source,
        &playback,
        preferences,
        private_session,
        title_update,
    );
}

/// The write half of [`save_current_progress`]: record what `playback` observed
/// for `source` and save the history. Whether the write lands is the shared
/// store's rule (private session, a source removed or cleared while it played).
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
    if let Err(error) = state.history.save() {
        eprintln!("Failed to save history: {error}");
    }
    if let Some(duration) = duration.filter(|_| position.is_finite()) {
        state.progress_reporter.observe(
            private_session,
            &source.history_key(),
            position,
            duration,
            false,
        );
    }
}

/// Persist the successful `FileLoaded` edge for a URL. This is separate from the
/// periodic progress sample because a live source may never expose a finite duration.
pub(crate) fn record_successful_url_open(state: &Rc<RefCell<PlayerState>>) {
    let snapshot = {
        let state = state.borrow();
        if state.media_load_state != network_media::MediaLoadState::Playing {
            return;
        }
        let Some(url) = state.current_url.clone() else {
            return;
        };
        let duration = state
            .mpv
            .as_ref()
            .and_then(|mpv| mpv.observed_playback_state().duration);
        let title = current_media_title(&state);
        let title_update = if state.replay_engine_path.is_some() || title.trim().is_empty() {
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve
        } else {
            okp_core::nfo_metadata::HistoryTitleUpdate::Set(title)
        };
        (url, duration, state.private_session, title_update)
    };

    let (url, duration, private_session, title_update) = snapshot;
    let mut state = state.borrow_mut();
    state.url_history_load_confirmed = true;
    state.history.record_source_opened(
        &PlaylistItem::Url(url.clone()),
        duration,
        private_session,
        title_update,
    );
    if let Err(error) = state.history.save() {
        eprintln!("Failed to save history: {error}");
    }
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
    if state.private_session
        || !state.url_history_load_confirmed
        || state.media_load_state != network_media::MediaLoadState::Playing
    {
        return;
    }
    let Some(url) = state.current_url.clone() else {
        return;
    };
    let generation = state.source_generation;
    state.screenshot_jobs.prepare_url_poster(url, generation);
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
    if ended_path.is_some_and(|ended| !current_engine_path_matches(state, ended)) {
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

    let mut state = state.borrow_mut();
    let Some(duration) = state.history.mark_source_finished(&source, private_session) else {
        // No history row: a clip shorter than the persistence interval, or an open
        // that went straight to the end. Finishing must not start listing files that
        // were never listed, so the history stays untouched — but reporting progress
        // and listing a file in History are independent concerns, and the reporter's
        // end-of-file contract still owes the sink its completion. The engine has
        // already unloaded and observes no duration, so report from the last one the
        // pump observed for the ended source, carried on the `EndFile` event (#768).
        if let Some(duration) = ended_duration.filter(|value| value.is_finite() && *value > 0.0) {
            state.progress_reporter.observe(
                private_session,
                &source.history_key(),
                duration,
                duration,
                true,
            );
        }
        return;
    };
    if let Err(error) = state.history.save() {
        eprintln!("Failed to save history: {error}");
    }
    // Reported at the end of the file, not at the zero the history entry now holds:
    // those are different questions. Zero is where the next open should start; the end
    // is how far this viewing got, and every observation the reporter is handed also
    // emits a progress fraction. Reporting zero here would hand a sink a completed file
    // sitting at 0%, and would say so even when the `Watched` event is suppressed
    // because an earlier sample already crossed the threshold.
    state.progress_reporter.observe(
        private_session,
        &source.history_key(),
        duration,
        duration,
        true,
    );
}

pub(crate) fn current_engine_path_matches(
    state: &Rc<RefCell<PlayerState>>,
    engine_path: &str,
) -> bool {
    let state = state.borrow();
    if let Some(path) = state.replay_engine_path.as_ref() {
        return path.to_string_lossy() == engine_path;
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
    {
        let mut state = state.borrow_mut();
        // Keep the physical identity until load_media_url saves outgoing progress;
        // cached media titles must not replace the original page title in History.
        state.replay_cache_pin = None;
        let selector = configured_url_load_options(&state.settings, &url)
            .ytdl_format()
            .map(str::to_owned);
        state.replay_cache.reject(&url, selector.as_deref());
    }
    load_media_url_with_intent(
        state,
        url,
        okp_core::history::HistoryOpenIntent::Automatic,
        true,
    );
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
    let path = import.into_path();
    if !is_subtitle_path(&path) || !has_loaded_media(state) {
        return false;
    }

    let result = {
        let state = state.borrow();
        state.mpv.as_ref().map(|mpv| mpv.add_subtitle_file(&path))
    };

    match result {
        Some(Ok(())) => true,
        Some(Err(error)) => {
            eprintln!(
                "Subtitle queued until media is ready '{}': {error}",
                path.display()
            );
            state.borrow_mut().pending_subtitles.push(path);
            false
        }
        None => false,
    }
}

pub(crate) fn try_pending_subtitles(state: &Rc<RefCell<PlayerState>>) {
    let pending = {
        let mut state = state.borrow_mut();
        if !has_loaded_media_state(&state) || state.pending_subtitles.is_empty() {
            return;
        }

        std::mem::take(&mut state.pending_subtitles)
    };

    let mut retry = Vec::new();
    for path in pending {
        let result = {
            let state = state.borrow();
            state.mpv.as_ref().map(|mpv| mpv.add_subtitle_file(&path))
        };

        if !matches!(result, Some(Ok(()))) {
            retry.push(path);
        }
    }

    if !retry.is_empty() {
        state.borrow_mut().pending_subtitles.extend(retry);
    }
}

pub(crate) fn is_media_path(path: &Path) -> bool {
    media_formats::is_media(path)
}

pub(crate) fn is_media_url(url: &str) -> bool {
    media_formats::is_playable_url(Some(url))
}

/// True when the YouTube resolver ([`youtube_open::YOUTUBE_RESOLVER`]) is installed on the
/// host `PATH`. mpv's `ytdl` hook shells out to it to turn a YouTube page URL into a real
/// stream; without it a YouTube link has no engine path, so the "Open URL" surface shows the
/// missing-tooling state ([`youtube_open::tooling_missing_notice`]) instead of handing the
/// URL to libmpv only to fail with a generic error. This is a quick `PATH` scan (not a
/// blocking engine read), so it is safe to call on the UI thread when the dialog is built.
pub(crate) fn youtube_resolver_available() -> bool {
    find_executable(youtube_open::YOUTUBE_RESOLVER).is_some()
}

pub(crate) fn is_subtitle_path(path: &Path) -> bool {
    media_formats::is_subtitle(path)
}

pub(crate) fn is_playlist_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            let extension = extension.to_ascii_lowercase();
            extension == "m3u" || extension == "m3u8"
        })
        .unwrap_or(false)
}

pub(crate) fn shuffle_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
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
            playlist: Playlist::from_items(items, Some(&current), false),
            media_load_state: network_media::MediaLoadState::Playing,
            history,
            ..PlayerState::default()
        }))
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
            QueueRequestOutcome::Queued(1)
        );
        assert_eq!(
            state.borrow().playlist.items(),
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
            assert_eq!(state.playlist.current(), Some(&clip()));
            assert_eq!(
                state.playlist.items(),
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
        record_successful_url_open(&state);
        let rows = state.borrow().history.search("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source(), clip());
    }

    /// What the periodic progress save observes 10 s after the user cleared History.
    fn progress_save(state: &Rc<RefCell<PlayerState>>, source: &PlaylistItem, at: f64) {
        record_progress_sample(
            &mut state.borrow_mut(),
            source,
            &okp_mpv::PlaybackState {
                time_pos: Some(at),
                duration: Some(600.0),
                ..okp_mpv::PlaybackState::default()
            },
            history::PlaybackPreferences::default(),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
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
        progress_save(&state, &source, 120.0);
        assert_eq!(state.borrow().history.entry_count(), 1);

        assert_eq!(
            crate::playback::clear_history_state(&mut state.borrow_mut()).ok(),
            Some(1)
        );
        progress_save(&state, &source, 130.0);
        assert_eq!(
            state.borrow().history.entry_count(),
            0,
            "a progress save after Clear must not bring the playing file back"
        );
        assert_eq!(
            history::HistoryStore::open_test(history_path.clone()).entry_count(),
            0
        );

        // Opening the file again is explicit: it records from then on.
        load_media_path(&state, path.clone());
        progress_save(&state, &source, 140.0);
        assert_eq!(
            history::HistoryStore::open_test(history_path).resume_position_for_source(&source),
            Some(140.0)
        );
    }

    #[test]
    fn clearing_an_empty_history_while_a_file_plays_keeps_it_out() {
        // The file plays but its first progress save has not happened yet.
        let root = tempfile::tempdir().expect("temporary history directory");
        let path = root.path().join("movie.mkv");
        fs::write(&path, []).expect("test media should be written");
        let source = PlaylistItem::Local(path.clone());
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        load_media_path(&state, path);

        assert_eq!(
            crate::playback::clear_history_state(&mut state.borrow_mut()).ok(),
            Some(0)
        );
        progress_save(&state, &source, 15.0);
        assert_eq!(state.borrow().history.entry_count(), 0);
    }

    #[test]
    fn an_open_restores_remembered_position_and_choices_except_in_a_private_session() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let path = root.path().join("movie.mkv");
        let source = PlaylistItem::Local(path.clone());
        let choices = history::PlaybackPreferences {
            subtitle_delay: Some(0.25),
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

        remember_loaded_media_with_playlist(&state, path.clone(), Vec::new());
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

        state.borrow_mut().private_session = true;
        remember_loaded_media_with_playlist(&state, path.clone(), Vec::new());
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
        assert!(restart_current_file_preferences(&state, &path).is_none());

        state.borrow_mut().private_session = false;
        assert_eq!(
            restart_current_file_preferences(&state, &path),
            Some(choices)
        );
    }

    #[test]
    fn play_next_url_is_next_and_opens_when_chosen_in_up_next() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let state = playing_local(
            history::HistoryStore::open_test(root.path().join("history.json")),
            vec![local("/media/current.mkv"), local("/media/later.mkv")],
        );

        assert_eq!(
            queue_playlist_items(&state, vec![clip()], QueueInsertMode::PlayNext),
            QueueRequestOutcome::Queued(1)
        );
        assert_eq!(
            state.borrow().playlist.items(),
            [
                local("/media/current.mkv"),
                clip(),
                local("/media/later.mkv")
            ]
        );
        assert_eq!(state.borrow().playlist.peek_next(), Some(&clip()));

        assert!(jump_playlist_index(&state, 1));
        let state = state.borrow();
        assert_eq!(state.current_url.as_deref(), Some(CLIP));
        assert!(state.current_file.is_none());
        assert_eq!(state.playlist.current_index(), Some(1));
    }

    #[test]
    fn queue_request_reports_why_nothing_was_queued() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let history = || history::HistoryStore::open_test(root.path().join("history.json"));

        let idle = Rc::new(RefCell::new(PlayerState {
            history: history(),
            ..PlayerState::default()
        }));
        assert_eq!(
            queue_playlist_items(&idle, vec![clip()], QueueInsertMode::Append),
            QueueRequestOutcome::NothingLoaded
        );
        assert!(idle.borrow().playlist.items().is_empty());

        let state = playing_local(history(), vec![local("/media/current.mkv")]);
        assert_eq!(
            queue_playlist_items(
                &state,
                vec![
                    local("/media/readme.txt"),
                    PlaylistItem::Url("not a url".to_owned()),
                ],
                QueueInsertMode::Append,
            ),
            QueueRequestOutcome::NothingQueueable
        );
        // Repeats inside one request count once.
        assert_eq!(
            queue_playlist_items(&state, vec![clip(), clip()], QueueInsertMode::Append),
            QueueRequestOutcome::Queued(1)
        );
        for mode in [QueueInsertMode::Append, QueueInsertMode::PlayNext] {
            assert_eq!(
                queue_playlist_items(&state, vec![local("/media/current.mkv")], mode),
                QueueRequestOutcome::AlreadyQueued
            );
        }
        assert_eq!(
            queue_playlist_items(&state, vec![clip()], QueueInsertMode::Append),
            QueueRequestOutcome::AlreadyQueued
        );
        assert_eq!(
            state.borrow().playlist.items(),
            [local("/media/current.mkv"), clip()]
        );
    }

    #[test]
    fn only_http_urls_join_the_queue_never_engine_protocols_or_nested_requests() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let state = playing_local(
            history::HistoryStore::open_test(root.path().join("history.json")),
            vec![local("/media/current.mkv")],
        );
        let hostile = [
            "edl://clip.mp4,0,10;clip.mp4,20,10",
            "lavfi://testsrc",
            "memory://data",
            "smb://nas/share/clip.mp4",
            "rtsp://camera.example/stream",
            "ok-player://open?url=https%3A%2F%2Fclips.example%2Fa.mp4",
            "https://user@clips.example/clip.mp4",
        ];

        for mode in [QueueInsertMode::Append, QueueInsertMode::PlayNext] {
            for url in hostile {
                assert_eq!(
                    queue_playlist_items(&state, vec![PlaylistItem::Url(url.to_owned())], mode),
                    QueueRequestOutcome::NothingQueueable,
                    "{url} must not be queued ({mode:?})"
                );
            }
        }
        assert_eq!(
            state.borrow().playlist.items(),
            [local("/media/current.mkv")]
        );

        // A mixed request keeps the http(s) clip and drops the rest, so advancing can only
        // ever reach the clip.
        let mut request = hostile
            .map(|url| PlaylistItem::Url(url.to_owned()))
            .to_vec();
        request.insert(3, clip());
        assert_eq!(
            queue_playlist_items(&state, request, QueueInsertMode::Append),
            QueueRequestOutcome::Queued(1)
        );
        assert_eq!(
            state.borrow().playlist.items(),
            [local("/media/current.mkv"), clip()]
        );
    }

    #[test]
    fn local_file_requests_keep_the_menu_action_semantics() {
        let root = tempfile::tempdir().expect("temporary history directory");
        let state = playing_local(
            history::HistoryStore::open_test(root.path().join("history.json")),
            vec![local("/media/current.mkv"), local("/media/queued.mkv")],
        );

        // Non-media entries and repeats are dropped before the queue sees them, as
        // `unique_media_paths` did for the Add to Queue / Play Next dialogs.
        assert_eq!(
            queue_playlist_items(
                &state,
                vec![
                    local("/media/notes.txt"),
                    local("/media/new.mp4"),
                    local("/media/new.mp4"),
                    local("/media/queued.mkv"),
                    local("/media/album.flac"),
                ],
                QueueInsertMode::Append,
            ),
            QueueRequestOutcome::Queued(2)
        );
        assert_eq!(
            state.borrow().playlist.items(),
            [
                local("/media/current.mkv"),
                local("/media/queued.mkv"),
                local("/media/new.mp4"),
                local("/media/album.flac"),
            ]
        );

        assert_eq!(
            queue_playlist_items(
                &state,
                vec![local("/media/album.flac")],
                QueueInsertMode::PlayNext
            ),
            QueueRequestOutcome::Queued(1)
        );
        assert_eq!(
            state.borrow().playlist.items(),
            [
                local("/media/current.mkv"),
                local("/media/album.flac"),
                local("/media/queued.mkv"),
                local("/media/new.mp4"),
            ]
        );
        assert_eq!(state.borrow().playlist.current_index(), Some(0));
    }
}

#[cfg(test)]
mod folder_up_next_tests {
    use super::*;
    use okp_session::folder_scan::{FolderReader, FolderScans, OpenScans};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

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
            std::fs::read_to_string(path)
        }
    }

    fn state_reading_through(
        history_root: &Path,
        reader: Arc<dyn FolderReader>,
    ) -> Rc<RefCell<PlayerState>> {
        Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history_root.join("history.json")),
            folder_scans: FolderScans::with_reader(Arc::clone(&reader)),
            open_scans: OpenScans::with_reader(reader),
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

    /// Runs the shell's poll step until Up Next holds `len` items or the deadline passes.
    fn poll_until_len(state: &Rc<RefCell<PlayerState>>, len: usize) -> Vec<PlaylistItem> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            apply_pending_folder_scan(state);
            let items = state.borrow().playlist.items().to_vec();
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
                state.playlist.items(),
                [PlaylistItem::Local(opened.clone())],
                "until the folder is listed, Up Next holds only the opened file"
            );
            assert_eq!(state.playlist.current_index(), Some(0));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while reader.entered() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(reader.entered(), 1, "the listing runs in the background");
        apply_pending_folder_scan(&state);
        assert_eq!(
            state.borrow().playlist.len(),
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
        assert_eq!(state.playlist.current_index(), Some(1));
        assert_eq!(state.playlist.current(), Some(&PlaylistItem::Local(opened)));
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
        apply_pending_folder_scan(&state);
        let state = state.borrow();
        assert_eq!(state.playlist.items(), filled);
        assert_eq!(state.playlist.current(), Some(&PlaylistItem::Local(newer)));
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
            state.borrow().playlist.current(),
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
        apply_pending_folder_scan(&state);
        assert!(state.borrow().playlist.is_empty());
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
        assert_eq!(state.borrow().playlist.len(), 1);

        reader.release();
        let filled = poll_until_len(&state, expected.len());
        assert_eq!(
            filled, expected,
            "ordering and content match the old listing"
        );
        let state = state.borrow();
        assert_eq!(
            state.playlist.current(),
            Some(&PlaylistItem::Local(opened.clone()))
        );
        assert_eq!(
            state.playlist.current_index(),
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
            state.playlist.items().to_vec(),
            state.playlist.current_index(),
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
        settle_folder_up_next(&state);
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
        let deadline = Instant::now() + Duration::from_secs(5);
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
        assert_eq!(apply_pending_open_scan(&state), None);
        assert_eq!(
            state.borrow().current_file,
            None,
            "nothing plays until the folder is read"
        );
        assert!(state.borrow().playlist.is_empty());

        reader.release();
        assert_eq!(settle_open(&state), None);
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
        assert_eq!(settle_open(&state), None);
        let expected = played_synchronously(paths);
        assert_eq!(expected.0.len(), 4_000, "the fixture's media count");
        assert_eq!(
            played(&state),
            expected,
            "ordering and content match the old open"
        );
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
        assert_eq!(settle_open(&state), None);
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
        settle_folder_up_next(&state);
        let after_newer = played(&state);

        // The older read finishes after all; nothing of it plays.
        reader.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(apply_pending_open_scan(&state), None);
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
        assert_eq!(apply_pending_open_scan(&state), None);
        assert_eq!(played(&state).2, Some(film));
        assert!(!state.borrow().open_scans.is_scanning());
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
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            reader.entered(),
            1,
            "a read that cannot be stopped is reused, not stacked"
        );

        reader.release();
        assert_eq!(settle_open(&state), None);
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
        assert_eq!(apply_pending_open_scan(&state), None);
        assert_eq!(state.borrow().current_file, None);
        assert!(state.borrow().playlist.is_empty());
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
        assert_eq!(settle_open(&state), Some("Folder has no playable media"));
        assert_eq!(state.borrow().current_file, None);
        let synchronous = Rc::new(RefCell::new(PlayerState::default()));
        assert!(!load_selected_local_paths_synchronously(
            &synchronous,
            vec![folder.path().to_path_buf()]
        ));
    }
}

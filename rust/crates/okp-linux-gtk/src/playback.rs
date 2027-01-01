use super::*;

pub(crate) fn repeat_mode_label(mode: RepeatMode) -> &'static str {
    match mode {
        RepeatMode::Off => "Repeat Off",
        RepeatMode::One => "Repeat One",
        RepeatMode::All => "Repeat All",
    }
}

pub(crate) fn apply_playback_settings_defaults(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    let repeat_mode = RepeatMode::from_settings_value(state.settings.repeat_mode());
    let auto_advance = state.settings.auto_advance_enabled();
    let shuffle = state.settings.shuffle_enabled();
    state
        .playlist
        .apply_defaults(repeat_mode, shuffle, auto_advance);
}

pub(crate) fn with_mpv(
    state: &Rc<RefCell<PlayerState>>,
    command: impl FnOnce(&Mpv) -> Result<(), okp_mpv::MpvError>,
) -> bool {
    if let Some(mpv) = state.borrow().mpv.as_ref()
        && let Err(error) = command(mpv)
    {
        eprintln!("mpv command failed: {error}");
        return false;
    }

    state.borrow().mpv.is_some()
}

pub(crate) fn toggle_play_pause(state: &Rc<RefCell<PlayerState>>) {
    if !crate::queue_resume::play_page(state, None) {
        play_or_pause(state);
    }
}

/// The viewer presses Play or Pause. Play of what waits for it is the last choice: what was
/// chosen before, and is not there yet, does not open over it.
pub(crate) fn play_or_pause(state: &Rc<RefCell<PlayerState>>) -> bool {
    if is_over_a_failure(state) {
        return play_failed_song(state);
    }
    if would_start_what_waits(state) {
        crate::playlist_ops::choose(state);
    }
    switch_pause(state)
}

/// A click on the picture, which may be the first of two, does the same. The caller makes it
/// the last choice.
pub(crate) fn click_on_the_picture(state: &Rc<RefCell<PlayerState>>) -> bool {
    !is_over_a_failure(state) && switch_pause(state)
}

/// Play over the card of a song of the library is its Retry: its bar stays under the listener's hand,
/// and says that the song is paused. Returns whether that is what failed.
pub(crate) fn play_failed_song(state: &Rc<RefCell<PlayerState>>) -> bool {
    let song = is_failed_song(&state.borrow());
    if song {
        crate::playlist_ops::retry_failed_media(state);
    }
    song
}

pub(crate) fn is_failed_song(state: &PlayerState) -> bool {
    state.media_load_state == network_media::MediaLoadState::Failed
        && matches!(&state.retry_load_source, Some(network_media::LoadFailureSource::Url(url))
            if okp_core::jellyfin::is_song(url) && state.current_url.as_ref() == Some(url))
}

/// Behind a failure card the engine has nothing to pause or to play. It would keep a pause without a
/// word, and open what follows in it.
///
/// Unless something else was refused, as an old link of the library is, and what was open plays on.
/// Of a file that has just failed the engine may still tell the place of the one before.
fn is_over_a_failure(state: &Rc<RefCell<PlayerState>>) -> bool {
    let open = crate::playlist_ops::current_load_failure_source(state);
    let state = state.borrow();
    let another_was_refused = state.retry_load_source.is_some() && state.retry_load_source != open;
    let plays_on = another_was_refused
        && state
            .mpv
            .as_ref()
            .is_some_and(|mpv| mpv.observed_playback_state().time_pos.is_some());
    state.media_load_state == network_media::MediaLoadState::Failed && !plays_on
}

/// Whether the switch of the pause would now start what waits for Play. A pause starts nothing, and
/// neither does a press over a failure.
pub(crate) fn would_start_what_waits(state: &Rc<RefCell<PlayerState>>) -> bool {
    let state = state.borrow();
    state.history.awaiting_play()
        && state.media_load_state != network_media::MediaLoadState::Failed
        && state
            .mpv
            .as_ref()
            .is_some_and(|mpv| mpv.observed_playback_state().paused)
}

/// The viewer pauses, or ends a pause, and the pause is theirs from now on.
pub(crate) fn switch_pause(state: &Rc<RefCell<PlayerState>>) -> bool {
    let starts = would_start_what_waits(state);
    {
        let mut state = state.borrow_mut();
        state.play_taken_back = None;
        state.history.release_hold();
    }
    let sent = with_mpv(state, Mpv::cycle_pause);
    if sent {
        let mut state = state.borrow_mut();
        state.played_while_loading = starts.then_some(state.source_generation);
    }
    sent
}

/// What waited for Play before a click that was the first of two, until the engine has surely told
/// of the pause that is back.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlayTakenBack {
    source_generation: u64,
    /// The pause was the player's own.
    held: bool,
    at: Instant,
}

/// The second click of two takes back the Play of the first. What `waited` for Play waits again, and
/// in the pause of the player when it was `held` there.
pub(crate) fn take_play_back(state: &Rc<RefCell<PlayerState>>, waited: bool, held: bool) -> bool {
    let sent = switch_pause(state);
    if sent {
        state.borrow_mut().played_while_loading = None;
    }
    if sent && (waited || held) {
        let mut state = state.borrow_mut();
        state.play_taken_back = Some(PlayTakenBack {
            source_generation: state.source_generation,
            held,
            at: Instant::now(),
        });
        wait_for_play_again(&mut state, held);
    }
    sent
}

fn wait_for_play_again(state: &mut PlayerState, held: bool) {
    if held {
        state.history.holds_for_play();
    } else {
        state.history.restored_item_loads();
    }
}

/// The poll of the window looks at the engine, which tells of a pause a moment after it was asked
/// for. Until then History hears of a play that is over, and takes it for the Play that was waited
/// for.
pub(crate) fn keep_waiting_after_play_was_taken_back(state: &mut PlayerState) {
    let Some(taken) = state.play_taken_back else {
        return;
    };
    let paused = state
        .mpv
        .as_ref()
        .is_some_and(|mpv| mpv.observed_playback_state().paused);
    if taken.source_generation != state.source_generation {
        state.play_taken_back = None;
    } else if paused {
        wait_for_play_again(state, taken.held);
        if taken.at.elapsed() > Duration::from_secs(1) {
            state.play_taken_back = None;
        }
    }
}

pub(crate) fn has_loaded_media(state: &Rc<RefCell<PlayerState>>) -> bool {
    has_loaded_media_state(&state.borrow())
}

pub(crate) fn has_loaded_media_state(state: &PlayerState) -> bool {
    state.current_file.is_some() || state.current_url.is_some()
}

/// The playback state the transport, MPRIS and the now-playing chip show. After a failed open
/// the idle engine still reports itself unpaused, which read as media playing at 0:00.
pub(crate) fn presented_playback(
    state: &PlayerState,
    playback: Option<PlaybackState>,
) -> Option<PlaybackState> {
    let failed = state.media_load_state == network_media::MediaLoadState::Failed;
    playback.map(|playback| PlaybackState {
        paused: playback.paused || failed,
        ..playback
    })
}

pub(crate) fn set_volume_from_ui(state: &Rc<RefCell<PlayerState>>, volume: f64) {
    let volume = {
        let mut state = state.borrow_mut();
        let volume = state.volume_state.set_level(volume);
        state.pending_volume = Some(volume);
        volume
    };
    let result = state
        .borrow()
        .mpv
        .as_ref()
        .map(|mpv| mpv.set_volume(volume));
    match result {
        Some(Ok(())) => {
            save_volume_setting(state, volume);
        }
        None => {
            state.borrow_mut().pending_volume = None;
            save_volume_setting(state, volume);
        }
        Some(Err(error)) => {
            state.borrow_mut().pending_volume = None;
            eprintln!("Failed to set volume: {error}");
        }
    }
}

pub(crate) fn adjust_volume(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    delta: f64,
) {
    if state.borrow().mpv.is_none() {
        return;
    }
    let updated_volume = {
        let mut state = state.borrow_mut();
        let volume = state.volume_state.nudge(delta);
        state.pending_volume = Some(volume);
        volume
    };

    if !with_mpv(state, |mpv| mpv.set_volume(updated_volume)) {
        state.borrow_mut().pending_volume = None;
        return;
    }

    save_volume_setting(state, updated_volume);
    status_toast.show(&format!("Volume {}%", updated_volume.round() as i64));
}

pub(crate) fn toggle_volume_mute(state: &Rc<RefCell<PlayerState>>) {
    if state.borrow().mpv.is_none() {
        return;
    }
    let updated_volume = {
        let mut state = state.borrow_mut();
        let volume = state.volume_state.toggle_mute();
        state.pending_volume = Some(volume);
        volume
    };

    if !with_mpv(state, |mpv| mpv.set_volume(updated_volume)) {
        state.borrow_mut().pending_volume = None;
        return;
    }

    // Mute lasts for this launch. Saving it as level 0 would open the next one silent, with
    // the level behind the mute lost and an unmute that jumps to full volume.
    let kept_volume = state.borrow().volume_state.remembered_nonzero();
    save_volume_setting(state, kept_volume);
}

pub(crate) fn save_volume_setting(state: &Rc<RefCell<PlayerState>>, volume: f64) {
    let mut state = state.borrow_mut();
    state.settings.set_volume(volume);
    save_settings_soon(&mut state, false);
}

/// Write the settings once no more steps of a slider or the wheel come: every write waits for
/// the disk, and this is the thread of the window.
pub(crate) fn save_settings_soon(state: &mut PlayerState, tell: bool) {
    let due = Instant::now() + Duration::from_millis(400);
    let tell = tell || state.settings_due.is_some_and(|(_, tell)| tell);
    state.settings_due = Some((due, tell));
}

/// Write what [`save_settings_soon`] left, when it is due at `now`. False when the viewer has
/// to be told that it failed.
pub(crate) fn save_due_settings(state: &mut PlayerState, now: Instant) -> bool {
    match state.settings_due {
        Some((due, tell)) if due <= now => save_settings_now(state) || !tell,
        _ => true,
    }
}

/// Write the settings before the player closes. Returns whether they are saved.
pub(crate) fn save_settings_now(state: &mut PlayerState) -> bool {
    state.settings_due = None;
    state
        .settings
        .save()
        .inspect_err(|error| eprintln!("Failed to save settings: {error}"))
        .is_ok()
}

pub(crate) fn adjust_subtitle_delay(state: &Rc<RefCell<PlayerState>>, delta_seconds: f64) {
    let target = crate::file_choices::subtitle_delay(&state.borrow()) + delta_seconds;
    if with_mpv(state, |mpv| mpv.set_subtitle_delay(target)) {
        save_current_preferences_with_subtitle_delay(state, target);
    }
}

pub(crate) fn adjust_subtitle_scale(state: &Rc<RefCell<PlayerState>>, delta: f64) {
    let current = state
        .borrow()
        .mpv
        .as_ref()
        .map(Mpv::observed_subtitle_scale)
        .unwrap_or(okp_core::subtitle_style::DEFAULT_SCALE);
    let target = okp_core::subtitle_style::normalized_scale(Some(current + delta));
    if with_mpv(state, |mpv| mpv.set_subtitle_scale(target)) {
        save_current_preferences_with_subtitle_scale(state, target);
    }
}

pub(crate) fn set_subtitle_style_setting(
    state: &Rc<RefCell<PlayerState>>,
    key: &str,
) -> Result<(), &'static str> {
    let style = okp_core::subtitle_style::from_key(Some(key));
    {
        let mut state = state.borrow_mut();
        state.settings.set_subtitle_style(style.key);
        if let Err(error) = state.settings.save() {
            eprintln!("Failed to save subtitle style: {error}");
            return Err("Could not save subtitle style");
        }
    }
    if !with_mpv(state, |mpv| mpv.set_subtitle_style(style.options)) && state.borrow().mpv.is_some()
    {
        eprintln!("Failed to apply subtitle style");
        return Err("Could not apply subtitle style");
    }
    Ok(())
}

pub(crate) fn screenshot_context(
    state: &Rc<RefCell<PlayerState>>,
) -> Option<(Option<PathBuf>, okp_core::screenshot::SavedCaptureContext)> {
    let (has_media, current_file, context) = {
        let state = state.borrow();
        let position = state
            .mpv
            .as_ref()
            .map(|mpv| mpv.observed_playback_state())
            .and_then(|playback| playback.time_pos);
        (
            has_loaded_media_state(&state) && state.mpv.is_some(),
            state.current_file.clone(),
            okp_core::screenshot::SavedCaptureContext {
                source_generation: state.source_generation,
                seek_generation: state.seek_generation,
                position,
            },
        )
    };

    if !has_media {
        return None;
    }

    Some((current_file, context))
}

pub(crate) fn save_screenshot(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    include_subtitles: bool,
) {
    let Some((current_file, request_context)) = screenshot_context(state) else {
        status_toast.show("Open media first");
        return;
    };
    let state = state.borrow();
    let directory = okp_core::screenshot::resolve_screenshot_dir(
        state.settings.screenshot_directory().as_deref(),
        &okp_core::screenshot::default_screenshot_dir(),
    );
    let mode = if include_subtitles {
        okp_core::screenshot::ScreenshotMode::WithSubtitles
    } else {
        okp_core::screenshot::ScreenshotMode::Clean
    };
    state.screenshots.start_saved(
        directory,
        current_file,
        request_context,
        state.settings.screenshot_format(),
        mode,
    );
}

pub(crate) fn copy_frame_to_clipboard(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
) {
    let Some((_, request_context)) = screenshot_context(state) else {
        status_toast.show("Open media first");
        return;
    };

    state.borrow().screenshots.start_clipboard(request_context);
}

pub(crate) fn drain_screenshot_jobs(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    status_toast.drain_file_reveal_jobs();
    let current_context = current_screenshot_context(state);
    let events = {
        let mut guard = state.borrow_mut();
        let state = &mut *guard;
        let mpv = state.mpv.as_ref();
        state.screenshots.poll_with(
            &mut |include_subtitles, request_id| {
                mpv.ok_or_else(|| "media closed".to_owned())
                    .and_then(|mpv| {
                        mpv.screenshot_raw_async_with_userdata(include_subtitles, request_id)
                            .map_err(|error| error.to_string())
                    })
            },
            current_context,
        )
    };
    for event in events {
        present_screenshot_event(state, status_toast, event);
    }
}

/// What the screenshot coordinator checks a capture against: the loaded media's source and
/// seek generations and the playhead, or `None` while nothing is loaded.
fn current_screenshot_context(
    state: &Rc<RefCell<PlayerState>>,
) -> Option<okp_core::screenshot::SavedCaptureContext> {
    let state = state.borrow();
    if !has_loaded_media_state(&state) {
        return None;
    }
    state
        .mpv
        .as_ref()
        .map(|mpv| okp_core::screenshot::SavedCaptureContext {
            source_generation: state.source_generation,
            seek_generation: state.seek_generation,
            position: mpv.observed_playback_state().time_pos,
        })
}

/// Present one outcome of the session screenshot coordinator: the saved toast (its path
/// reveals the file, #629), the clipboard copy, or the explicit cancel/failure.
fn present_screenshot_event(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    event: ScreenshotEvent,
) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        // Which coordinator outcome the shell presented, for Xvfb smokes.
        let kind = match &event {
            ScreenshotEvent::CaptureDispatched { .. } => "capture-dispatched",
            ScreenshotEvent::Saved { .. } => "saved",
            ScreenshotEvent::ClipboardReady { .. } => "clipboard-ready",
            ScreenshotEvent::Canceled { .. } => "canceled",
            ScreenshotEvent::Failed { .. } => "failed",
            ScreenshotEvent::SettingsChanged {} => "settings-changed",
        };
        eprintln!("interaction: screenshot-event={kind}");
    }
    match event {
        ScreenshotEvent::CaptureDispatched { .. } => {
            // `vo=libmpv` completes a paused capture only once a frame is rendered.
            let state = state.borrow();
            if let Some(render_loop) = state.native_render_loop.as_ref() {
                render_loop.render_for_screenshot();
            }
            crate::mpv_bridge::request_video_redraw(&state);
        }
        ScreenshotEvent::Saved { .. } => {
            let path = event.file_path().unwrap_or_default();
            eprintln!("Screenshot saved to {}", path.display());
            status_toast.show_saved_screenshot(&path);
        }
        ScreenshotEvent::ClipboardReady { request_id, .. } => {
            let path = event.file_path().unwrap_or_default();
            finish_clipboard_capture(&path, status_toast);
            state.borrow_mut().screenshots.consume_clipboard(request_id);
        }
        ScreenshotEvent::Canceled { message, .. } => {
            eprintln!("Canceled stale screenshot capture: {message}");
            status_toast.show(&message);
        }
        ScreenshotEvent::Failed { message, .. } => {
            eprintln!("Screenshot failed: {message}");
            status_toast.show(&message);
        }
        ScreenshotEvent::SettingsChanged {} => {}
    }
}

/// Route a libmpv `screenshot-raw` reply to the session coordinator.
pub(crate) fn complete_raw_screenshot(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    request_id: u64,
    frame: okp_mpv::RawScreenshot,
) {
    let Some(frame) = crate::feedback::take_frame(state, request_id, Some(frame)) else {
        return;
    };
    let frame = match &state.borrow().url_posters {
        Some(posters) => posters.take_frame(request_id, frame),
        None => Some(frame),
    };
    let Some(frame) = frame else {
        return;
    };
    let context = current_screenshot_context(state);
    let outcome = state
        .borrow_mut()
        .screenshots
        .handle_raw_screenshot_reply(request_id, frame, context);
    if let Some(Some(event)) = outcome {
        present_screenshot_event(state, status_toast, event);
    }
}

/// A libmpv command reply: a saved or clipboard screenshot that failed goes to the session
/// coordinator, a History poster capture to the session's URL posters.
pub(crate) fn complete_screenshot_capture(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    request_id: u64,
    error: i32,
) {
    if crate::feedback::fail_frame(state, request_id) {
        return;
    }
    if state
        .borrow()
        .url_posters
        .as_ref()
        .is_some_and(|posters| posters.fail_frame(request_id))
    {
        return;
    }
    let context = current_screenshot_context(state);
    let event = state
        .borrow_mut()
        .screenshots
        .handle_command_reply(request_id, error, context);
    if let Some(Some(event)) = event {
        present_screenshot_event(state, status_toast, event);
    }
}

fn finish_clipboard_capture(path: &Path, status_toast: &StatusToast) {
    match gdk::Texture::from_filename(path) {
        Ok(texture) => {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_texture(&texture);
                eprintln!("Frame copied to clipboard from {}", path.display());
                status_toast.show_screenshot("Frame copied", path);
            } else {
                status_toast.show("Clipboard unavailable");
            }
        }
        Err(error) => {
            eprintln!("Failed to load clipboard frame {}: {error}", path.display());
            status_toast.show("Couldn't copy the frame");
        }
    }
}

pub(crate) fn copy_current_time(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let time = {
        let state = state.borrow();
        state
            .mpv
            .as_ref()
            .map(|mpv| mpv.observed_playback_state())
            .and_then(|playback| playback.time_pos)
            .filter(|time| time.is_finite() && *time >= 0.0)
    };

    let Some(time) = time else {
        status_toast.show("Open media first");
        return;
    };

    let text = time_code::format(time);
    if let Some(display) = gdk::Display::default() {
        display.clipboard().set_text(&text);
        status_toast.show(&format!("Copied {text}"));
    } else {
        status_toast.show("Clipboard unavailable");
    }
}

pub(crate) fn open_current_file_location(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
) {
    let path = state.borrow().current_file.clone();
    let Some(path) = path else {
        status_toast.show("Not a local file");
        return;
    };

    status_toast.request_file_reveal(path);
}

pub(crate) fn seek_to_chapter(state: &Rc<RefCell<PlayerState>>, time: f64) {
    if time.is_finite() && time >= 0.0 {
        seek_absolute(state, time);
    }
}

/// Handle the explicit Detect chapters action through the shared detector: with no engine
/// it resolves at once to the honest unavailable state and playback continues untouched.
pub(crate) fn detect_chapters(detection: &RefCell<ChapterDetector>, status_toast: &StatusToast) {
    let outcome = detection.borrow_mut().begin();
    if let DetectOutcome::Unavailable { message } = outcome {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: chapter-detection=unavailable");
        }
        status_toast.show(message);
    }
}

pub(crate) fn jump_chapter(state: &Rc<RefCell<PlayerState>>, delta: i32) {
    let target = (|| {
        let state = state.borrow();
        let mpv = state.mpv.as_ref()?;
        let chapters = mpv.observed_chapters();
        let position = mpv.observed_playback_state().time_pos?;
        let times = chapters
            .iter()
            .map(|chapter| chapter.time)
            .collect::<Vec<_>>();
        let current = chapter_math::current_index(&times, position, chapter_math::DEFAULT_EPSILON);
        chapter_math::jump_target(current, delta, chapters.len())
            .and_then(|index| chapters.get(index))
            .map(|chapter| chapter.time)
    })();

    if let Some(target) = target {
        seek_to_chapter(state, target);
    }
}

/// What the transport's Previous (`-1`) or Next (`1`) button steps through where the open media
/// is now.
pub(crate) fn transport_step(
    state: &PlayerState,
    direction: i32,
) -> Option<chapter_math::TransportStep> {
    let (current, chapters) = state.mpv.as_ref().map_or((None, 0), |mpv| {
        let times: Vec<_> = mpv.observed_chapters().iter().map(|it| it.time).collect();
        let position = mpv.observed_playback_state().time_pos;
        let current = position.and_then(|position| {
            chapter_math::current_index(&times, position, chapter_math::DEFAULT_EPSILON)
        });
        (current, times.len())
    });
    chapter_math::transport_step(current, chapters, direction, state.playlist.list().len())
}

/// Run a press of the transport's Previous (`-1`) or Next (`1`) button.
pub(crate) fn step_transport(state: &Rc<RefCell<PlayerState>>, direction: i32) {
    let step = transport_step(&state.borrow(), direction);
    match step {
        Some(chapter_math::TransportStep::Chapter) => jump_chapter(state, direction),
        Some(chapter_math::TransportStep::Item) => {
            navigate_playlist(state, direction as isize);
        }
        None => {}
    }
}

/// Drop a bookmark at the current playhead. Bookmarks are per-file position marks
/// persisted in the shared history schema, so this needs a local file (streams are not
/// tracked) and honours the private session — matching Windows `HistoryService`, whose
/// writers no-op when incognito. The outcome is toasted after the borrow is released.
pub(crate) fn add_bookmark_at_position(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
) {
    let result: Result<f64, &'static str> = {
        let mut state = state.borrow_mut();
        if let Some(path) = state.current_file.clone() {
            let position = state
                .mpv
                .as_ref()
                .map(|mpv| mpv.observed_playback_state())
                .and_then(|playback| playback.time_pos)
                .filter(|time| time.is_finite() && *time >= 0.0);
            match position {
                None => Err("Open media first"),
                Some(position) => {
                    let private_session = state.private_session;
                    match state.history.add_bookmark_persisted(
                        &PlaylistItem::Local(path),
                        position,
                        None,
                        private_session,
                    ) {
                        Ok(okp_core::history::HistoryWriteResult::Changed) => Ok(position),
                        Ok(okp_core::history::HistoryWriteResult::Unchanged) => {
                            Err("Bookmark already here")
                        }
                        Ok(okp_core::history::HistoryWriteResult::Suppressed) => {
                            Err(okp_core::history::bookmark_suppressed_notice(
                                private_session,
                                okp_core::history::BookmarkWrite::Add,
                            ))
                        }
                        Err(error) => {
                            eprintln!("Failed to save bookmark: {error}");
                            Err("Couldn't save bookmark")
                        }
                    }
                }
            }
        } else {
            Err("Bookmarks need a local file")
        }
    };

    match result {
        Ok(position) => {
            status_toast.show(&format!("Bookmarked {}", time_code::format_clock(position)))
        }
        Err(message) => status_toast.show(message),
    }
}

/// Remove the bookmark at `time` for the current file (used by a bookmark row's own
/// trash button). Removal is a deliberate edit, so it is allowed in a private session —
/// only *creating* new marks is suppressed there.
pub(crate) fn remove_bookmark_at(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    time: f64,
) {
    let message = {
        let mut state = state.borrow_mut();
        let Some(path) = state.current_file.clone() else {
            return;
        };
        if state.private_session {
            status_toast.show("Private session — bookmark not removed");
            return;
        }
        match state
            .history
            .remove_bookmark_persisted(&PlaylistItem::Local(path), time)
        {
            Ok(true) => Some("Bookmark removed"),
            // Nothing matched — the row is already gone, so stay quiet.
            Ok(false) => None,
            Err(error) => {
                eprintln!("Failed to save history after removing bookmark: {error}");
                Some("Couldn't remove bookmark")
            }
        }
    };

    if let Some(message) = message {
        status_toast.show(message);
    }
}

pub(crate) fn seek_to_time(state: &Rc<RefCell<PlayerState>>, time: f64) -> bool {
    if !(time.is_finite() && time >= 0.0 && seek_absolute(state, time)) {
        return false;
    }
    // An absolute jump ends any run of relative seeks, so the next fine seek
    // re-bases on the observed snapshot rather than a now-unrelated projection.
    state.borrow_mut().pending_nav = None;
    true
}

/// Latest observed playback scalars for a media session, or `None` when nothing
/// is loaded. A plain snapshot read (no blocking mpv call), safe on the UI
/// thread, used to project navigation readouts.
pub(crate) fn observed_playback(state: &Rc<RefCell<PlayerState>>) -> Option<PlaybackState> {
    let state = state.borrow();
    if !has_loaded_media_state(&state) {
        return None;
    }
    state.mpv.as_ref().map(|mpv| mpv.observed_playback_state())
}

/// The transient navigation readout line (timecode + frame number when known)
/// for a projected `target` position, built from the observed frame rate.
pub(crate) fn nav_readout_for_target(state: &Rc<RefCell<PlayerState>>, target: f64) -> String {
    let fps = observed_playback(state).and_then(|playback| playback.container_fps);
    seek_readout::format_readout(target.max(0.0), fps)
}

/// Fine seek by `delta` seconds through the shared mpv seek command, then show
/// the projected timecode/frame readout in the transient toast.
pub(crate) fn seek_relative_with_readout(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    delta: f64,
) {
    let Some(playback) = observed_playback(state) else {
        return;
    };
    if !seek_relative(state, delta) {
        return;
    }

    let time = playback.time_pos.unwrap_or(0.0).max(0.0);
    let duration = playback.duration.unwrap_or(0.0).max(0.0);
    // Accumulate from the previous projection when the pump has not republished
    // `time_pos` yet, so two quick `→` presses report 35s then 40s, not 35s
    // twice while mpv queues both relative seeks.
    let pending = state.borrow().pending_nav;
    let next = seek_readout::advance_seek(time, delta, duration, pending);
    state.borrow_mut().pending_nav = Some(next);
    status_toast.show(&seek_readout::format_readout(
        next.projected_target,
        playback.container_fps,
    ));
}

/// Step one frame (`forward` = `.`, otherwise `,`) through the shared mpv
/// frame-step commands, which pause playback, then show the projected
/// frame readout in the transient toast.
pub(crate) fn frame_step_with_readout(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    forward: bool,
) {
    let Some(playback) = observed_playback(state) else {
        return;
    };
    let stepped = step_frame(state, forward);
    if !stepped {
        return;
    }

    let time = playback.time_pos.unwrap_or(0.0).max(0.0);
    let duration = playback.duration.unwrap_or(0.0).max(0.0);
    // Accumulate across repeated `.`/`,` presses so successive frame steps
    // report frame N+1, N+2, … instead of the first projected frame while the
    // pump has yet to republish `time_pos` for the paused, stepped video.
    let pending = state.borrow().pending_nav;
    let next =
        seek_readout::advance_frame_step(time, playback.container_fps, forward, duration, pending);
    state.borrow_mut().pending_nav = Some(next);
    status_toast.show(&seek_readout::format_readout(
        next.projected_target,
        playback.container_fps,
    ));
}

pub(crate) fn seek_absolute(state: &Rc<RefCell<PlayerState>>, seconds: f64) -> bool {
    let sent = with_mpv(state, |mpv| mpv.seek_absolute(seconds));
    if sent {
        advance_seek_generation(state);
    }
    sent
}

pub(crate) fn seek_relative(state: &Rc<RefCell<PlayerState>>, seconds: f64) -> bool {
    let sent = with_mpv(state, |mpv| mpv.seek_relative(seconds));
    if sent {
        advance_seek_generation(state);
    }
    sent
}

pub(crate) fn step_frame(state: &Rc<RefCell<PlayerState>>, forward: bool) -> bool {
    let sent = with_mpv(state, |mpv| {
        if forward {
            mpv.frame_step()
        } else {
            mpv.frame_back_step()
        }
    });
    if sent {
        advance_seek_generation(state);
    }
    sent
}

fn advance_seek_generation(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    state.seek_generation = state.seek_generation.wrapping_add(1);
    state.round.sought(Instant::now());
    if let Some(mpv) = state.mpv.as_ref() {
        mpv.started_again();
    }
    state.resolved_playback.seeked();
}

pub(crate) fn toggle_fullscreen(window: &gtk::ApplicationWindow, state: &Rc<RefCell<PlayerState>>) {
    if restore_compact_mode(window) {
        // Compact mode is never itself fullscreen, so leaving it always resolves
        // to entering fullscreen. Record the intent now and defer the request
        // until the restored chrome has laid out.
        request_fullscreen(window, state, true);
        log_fullscreen_video_geometry(window, state, "fullscreen-request-enter-compact");
        let window = window.clone();
        glib::idle_add_local_once(move || window.fullscreen());
        return;
    }
    // Decide from the eagerly-flipped intent, not the compositor's lagging
    // `is_fullscreen`, so a rapid second toggle still alternates instead of
    // repeating the previous request. See [`fullscreen_toggle`].
    let action = toggle_fullscreen_intent(window, state);
    log_fullscreen_video_geometry(
        window,
        state,
        match action {
            fullscreen_toggle::FullscreenAction::Enter => "fullscreen-request-enter",
            fullscreen_toggle::FullscreenAction::Leave => "fullscreen-request-leave",
        },
    );
    match action {
        fullscreen_toggle::FullscreenAction::Enter => window.fullscreen(),
        fullscreen_toggle::FullscreenAction::Leave => window.unfullscreen(),
    }
}

pub(crate) fn toggle_ab_loop(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let mut state = state.borrow_mut();
    let Some(mpv) = state
        .mpv
        .as_ref()
        .filter(|_| has_loaded_media_state(&state))
    else {
        status_toast.show("Open media first");
        return;
    };
    let was_active = state.ab_loop.is_active();
    match okp_session::seek_details::toggle_mpv_ab_loop(mpv) {
        Ok(points) => {
            crate::file_choices::looped(&mut state, points);
            if let Some(message) = okp_core::ab_loop::format_notice(
                okp_core::ab_loop::AbLoopPoints::new(points.a, points.b),
                was_active,
            ) {
                status_toast.show(&message);
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!("ab-loop-smoke: {message}");
                }
            }
        }
        Err(error) => {
            eprintln!("mpv command failed: {error}");
            status_toast.show("Could not update A-B loop");
        }
    }
}

pub(crate) fn sync_ab_loop_state(state: &Rc<RefCell<PlayerState>>, has_media: bool) {
    let ab_loop = if has_media {
        state
            .borrow()
            .mpv
            .as_ref()
            .map(|mpv| mpv.observed_ab_loop_state())
            .unwrap_or_default()
    } else {
        AbLoopState::default()
    };
    state.borrow_mut().ab_loop = ab_loop;
}

pub(crate) fn apply_video_geometry_action(
    state: &Rc<RefCell<PlayerState>>,
    action: VideoGeometryAction,
    status_toast: &StatusToast,
) {
    let target = {
        let state = state.borrow();
        let video_available = has_loaded_media_state(&state)
            && state
                .mpv
                .as_ref()
                .and_then(Mpv::observed_video_dimensions)
                .is_some();
        if !state
            .video_transform
            .action_enabled(video_available, action)
        {
            return;
        }
        let mut target = state.video_transform;
        target.apply(action);
        target
    };

    if with_mpv(state, |mpv| apply_video_geometry_to_mpv(mpv, target)) {
        state.borrow_mut().video_transform = target;
        save_current_video_geometry(state, target);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!(
                "interaction: video-geometry={action:?} zoom={} pan=({:.1},{:.1}) rotation={} fill={} deinterlace={}",
                target.zoom_percent(),
                target.pan_x,
                target.pan_y,
                target.rotation_degrees,
                target.fill_screen,
                target.deinterlace
            );
        }
        status_toast.show(&video_geometry_message(action, target));
    } else {
        status_toast.show("Could not update video");
    }
}

pub(crate) fn video_geometry_message(
    action: VideoGeometryAction,
    geometry: VideoGeometry,
) -> String {
    match action {
        VideoGeometryAction::SetAspect(aspect) => format!("Aspect: {}", aspect.label()),
        VideoGeometryAction::ZoomIn | VideoGeometryAction::ZoomOut => {
            format!("Zoom: {}%", geometry.zoom_percent())
        }
        VideoGeometryAction::PanLeft => "Pan: left".to_owned(),
        VideoGeometryAction::PanRight => "Pan: right".to_owned(),
        VideoGeometryAction::PanUp => "Pan: up".to_owned(),
        VideoGeometryAction::PanDown => "Pan: down".to_owned(),
        VideoGeometryAction::Center => "Image centered".to_owned(),
        VideoGeometryAction::RotateClockwise => {
            format!("Rotation: {}°", geometry.rotation_degrees)
        }
        VideoGeometryAction::ToggleFillScreen => format!(
            "Fill screen {}",
            if geometry.fill_screen { "on" } else { "off" }
        ),
        VideoGeometryAction::ToggleDeinterlace => format!(
            "Deinterlace {}",
            if geometry.deinterlace { "on" } else { "off" }
        ),
        VideoGeometryAction::Reset => "Video reset".to_owned(),
    }
}

pub(crate) fn reset_video_transform_for_new_media(state: &mut PlayerState) {
    state.video_transform.reset();
    if let Some(mpv) = state.mpv.as_ref()
        && let Err(error) = mpv.reset_video_transform()
    {
        eprintln!("Failed to reset video transform: {error}");
    }
}

pub(crate) fn cycle_repeat_mode(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let repeat_mode = state.borrow().playlist.list().repeat().cycle();
    set_repeat_mode_from_ui(state, status_toast, repeat_mode);
}

pub(crate) fn set_repeat_mode_from_ui(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    repeat_mode: RepeatMode,
) {
    let mut state = state.borrow_mut();
    crate::queue_resume::change_play_mode(&mut state, |queue| {
        queue.set_repeat(repeat_mode);
    });
    state.settings.set_repeat_mode(repeat_mode.settings_value());
    save_settings_or_toast(&mut state, status_toast);
}

pub(crate) fn toggle_shuffle(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let enabled = !state.borrow().playlist.list().shuffle();
    set_shuffle_from_ui(state, status_toast, enabled);
}

pub(crate) fn set_shuffle_from_ui(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    enabled: bool,
) {
    let mut state = state.borrow_mut();
    crate::queue_resume::change_play_mode(&mut state, |queue| {
        queue.set_shuffle(enabled);
    });
    state.settings.set_shuffle_enabled(enabled);
    save_settings_or_toast(&mut state, status_toast);
}

pub(crate) fn stepped_playback_speed(current: f64, faster: bool) -> Option<f64> {
    let current = if current.is_finite() && current > 0.0 {
        current
    } else {
        1.0
    };
    if faster {
        SPEED_PRESETS
            .into_iter()
            .find(|&preset| preset > current + 0.005)
    } else {
        SPEED_PRESETS
            .into_iter()
            .rfind(|&preset| preset < current - 0.005)
    }
}

pub(crate) fn step_playback_speed(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    faster: bool,
) {
    if state.borrow().mpv.is_none() || !has_loaded_media(state) {
        return;
    }
    let current = state
        .borrow()
        .pending_speed
        .unwrap_or_else(|| read_playback_speed(state));
    let Some(target) = stepped_playback_speed(current, faster) else {
        status_toast.show(&format!("Speed {}", controls::format_osc_speed(current)));
        return;
    };
    state.borrow_mut().pending_speed = Some(target);
    if with_mpv(state, |mpv| mpv.set_speed(target)) {
        save_current_preferences(state);
        status_toast.show(&format!("Speed {}", controls::format_osc_speed(target)));
    } else {
        state.borrow_mut().pending_speed = None;
    }
}

pub(crate) fn set_playback_speed_from_ui(state: &Rc<RefCell<PlayerState>>, speed: f64) {
    state.borrow_mut().pending_speed = Some(speed);
    if with_mpv(state, |mpv| mpv.set_speed(speed)) {
        save_current_preferences(state);
    } else {
        state.borrow_mut().pending_speed = None;
    }
}

pub(crate) fn toggle_auto_advance(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let mut state = state.borrow_mut();
    let enabled = !state.playlist.list().auto_advance();
    crate::queue_resume::change_play_mode(&mut state, |queue| {
        queue.set_auto_advance(enabled);
    });
    state.settings.set_auto_advance_enabled(enabled);
    save_settings_or_toast(&mut state, status_toast);
}

/// Turn the private session on or off, for the shell and its session history together.
pub(crate) fn set_private_session(state: &mut PlayerState, enabled: bool) {
    if enabled && !state.private_session {
        crate::file_choices::settle_server_film(state);
    }
    if enabled {
        state.server_film.close_stored();
        state.server_subtitles.stop(); // at once: nothing more is asked for or written
    }
    if state.private_session != enabled {
        state
            .remote
            .private_switched(enabled, state.source_generation);
        // As in the shared session, a link that is still being checked belongs to the time before.
        state.private_switches += 1;
    }
    state.private_session = enabled;
    state.remote.set_private(enabled);
    if enabled {
        crate::thumbnails::suspend_poster_generation();
        state.scribe_send.stop();
        if let Some(cancel) = state.storyboard_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        state.storyboard_frames.clear();
        state.storyboard_fetch_started = false;
        state.thumbnail_request_key = None; // the pictures of a file are made again
    }
    if let Some(view) = state.youtube.upgrade() {
        view.set_private(enabled);
    }
    state.history.set_private(enabled);
    if enabled {
        crate::queue_resume::private_session_switched(state, true);
    }
    state.playlist.private_session_changed(enabled);
    if let Some(parked) = state.lanes.parked_mut() {
        parked.queue.private_session_changed_aside(enabled);
    }
    state.queue_resume.set_private(enabled);
    if !enabled {
        okp_core::jellyfin::private_session_over();
        crate::queue_resume::private_session_switched(state, false);
    }
    state.karaoke.set_private(enabled);
    // Its queue is still looked up without the viewer's sign-in once it is over.
    let private = crate::playlist_ops::names_nothing(state);
    crate::playlist_ops::look_up_in_private(state, private);
    if let Some(posters) = &state.url_posters {
        posters.set_private(enabled);
    }
    crate::playlist_ops::keep_pictures_with_history(state);
    if !enabled {
        crate::file_choices::ask_for_the_other_server_subtitles(state);
    }
}

/// Switch the private session. Returns whether it is on now.
pub(crate) fn switch_private_session(state: &Rc<RefCell<PlayerState>>) -> bool {
    let enabled = !state.borrow().private_session;
    if enabled {
        let saves_public_history = {
            let mut state = state.borrow_mut();
            state.lanes.active() == okp_core::media_lanes::MediaLane::Video
                && current_history_source(&state)
                    .is_some_and(|source| state.history.prepare_private_local(&source))
        };
        if saves_public_history {
            save_current_progress(state);
        }
        crate::queue_resume::hold_for_private(&mut state.borrow_mut());
    } else {
        crate::queue_resume::prepare_private_return(state);
    }
    set_private_session(&mut state.borrow_mut(), enabled);
    if !enabled {
        let mut state = state.borrow_mut();
        if let Some(mpv) = &state.mpv {
            let playhead = crate::queue_resume::place_to_keep(mpv);
            let choices = crate::playlist_ops::read_current_playback_preferences(mpv);
            state.history.resume_public_local(playhead, choices);
        }
    }
    set_replay_cache_private_session(state, enabled);
    let library = state.borrow().library.upgrade();
    if let Some(library) = library {
        library.private_switched(enabled);
    }
    if enabled {
        let mut state = state.borrow_mut();
        // The place of a video that waited is not History's.
        if !crate::queue_resume::page_opening(&state) {
            state.pending_resume = None;
        }
        state.pending_preferences = None;
    } else {
        crate::queue_resume::reopen_after_private(state);
    }
    enabled
}

pub(crate) fn toggle_private_session(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    let enabled = switch_private_session(state);

    if !enabled {
        let library = state.borrow().library.upgrade();
        if let Some(library) = library {
            library.resume_queue(None);
        }
    }

    status_toast.show(if enabled {
        "Private session on — not saving history"
    } else {
        "Private session off"
    });
}

pub(crate) fn clear_history(state: &Rc<RefCell<PlayerState>>, status_toast: &Rc<StatusToast>) {
    let (locked, lock_reply) = mpsc::channel();
    let (finished, completion) = mpsc::channel();
    {
        let mut current = state.borrow_mut();
        if !current.server_film.memory.choices.has_background_storage() {
            let result = clear_history_state(&mut current);
            drop(current);
            report_history_clear(state, status_toast, result);
            return;
        }
        if current.server_film.history_clear.is_some() {
            return;
        }
        let (commit, decision) = mpsc::channel();
        current.server_film.history_clear = Some(commit);
        current
            .server_film
            .memory
            .choices
            .on_storage_worker(move |store| {
                let lock = match store.lock_to_clear() {
                    Ok(lock) => lock,
                    Err(error) => {
                        let _ = locked.send(Err(error));
                        return;
                    }
                };
                // Keep the lock and the clear in the same queue item. New reads and writes
                // stay behind the clear while GTK commits the History change.
                if locked.send(Ok(())).is_ok() && decision.recv().is_ok() {
                    let _ = finished.send(store.clear(lock));
                }
            });
    }
    let state = Rc::clone(state);
    let toast = Rc::clone(status_toast);
    glib::spawn_future_local(async move {
        let locked = crate::file_choices::subtitle_storage_result(lock_reply).await;
        let mut committed = false;
        let outcome = {
            let mut state = state.borrow_mut();
            let commit = state.server_film.history_clear.take();
            locked.and_then(|()| {
                clear_history_entries(&mut state, |state| {
                    let commit =
                        commit.ok_or_else(|| std::io::Error::other("History clear cancelled"))?;
                    commit
                        .send(())
                        .map_err(|_| std::io::Error::other("subtitle storage worker stopped"))?;
                    committed = true;
                    state.server_film.memory.reset_choices();
                    Ok(())
                })
            })
        };
        let cleanup = if committed {
            crate::file_choices::subtitle_storage_result(completion).await
        } else {
            Ok(())
        };
        report_history_clear(
            &state,
            &toast,
            outcome.and_then(|removed| cleanup.map(|()| removed)),
        );
    });
}

fn report_history_clear(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    result: std::io::Result<usize>,
) {
    // What was watched on the YouTube page is part of the history too.
    let youtube = state.borrow().youtube.upgrade();
    let youtube_cleared = result.is_err() || youtube.is_none_or(|view| view.clear_watched());
    match result {
        Ok(_) if !youtube_cleared => {
            status_toast.show("History cleared, but not what you watched on YouTube");
        }
        Ok(removed) => {
            status_toast.show(if removed == 0 {
                "History was already empty"
            } else {
                "Watch history cleared"
            });
        }
        Err(error) => {
            eprintln!("Failed to clear history: {error}");
            status_toast.show("Could not clear history");
        }
    }
}

/// Clear the watch history and return how many entries went, or nothing of it when another
/// player holds the subtitles chosen for the films of a server. The playing source
/// is handed to the shared store, which keeps it out of History until the user
/// opens it again, as on macOS (#1042).
pub(crate) fn clear_history_state(state: &mut PlayerState) -> std::io::Result<usize> {
    let lock = state.server_film.memory.lock_to_clear()?;
    clear_history_entries(state, |state| state.server_film.memory.clear(lock))
}

fn clear_history_entries(
    state: &mut PlayerState,
    clear_subtitles: impl FnOnce(&mut PlayerState) -> std::io::Result<()>,
) -> std::io::Result<usize> {
    let playing = current_history_source(state);
    let removed = state.history.clear_persisted(playing.as_ref())?;
    crate::playlist_ops::keep_pictures_with_history(state); // none of what plays from here on
    let posters = url_posters(state);
    posters.history_cleared();
    if let Some(cache_dir) = posters.cache_dir() {
        thumbnails::clear_local_posters(cache_dir);
        thumbnails::clear_media_pictures(cache_dir);
    }
    state.queue_resume.discard_held();
    crate::queue_resume::forget_queues(state, |_| true);
    crate::queue_resume::forget_places(state);
    if state.playlist.looks_for().is_some() {
        state.playlist.stop_opening(); // the row it was chosen from is gone
    }
    // The places in Jellyfin films are part of the history (#1584).
    let films = crate::queue_resume::open_films(state);
    let library = state.library.upgrade();
    let films_cleared = library.is_none_or(|library| library.clear_viewing(&films));
    // So are the subtitles chosen for them.
    state.server_film.suppress_stored(state.source_generation);
    state.server_film.forget_late();
    let subtitles = clear_subtitles(state);
    // The side panel and History/Continue Watching surfaces read directly from
    // this store on their next UI poll. Clearing the pending restore state keeps
    // the currently open file from re-applying data that no longer exists.
    state.pending_resume = None;
    state.pending_preferences = None;
    // And the videos that were sent to Scribe, with their texts.
    let sent = state.scribe_send.clear();
    if !films_cleared {
        return Err(std::io::Error::other("a place in a Jellyfin film stays"));
    }
    subtitles?;
    sent?;
    Ok(removed)
}

/// Who has to answer before the last choice of the viewer opens.
fn what_is_waited_for(state: &PlayerState) -> Option<&'static str> {
    let library = state.library.upgrade();
    if state.playlist.is_opening()
        || state
            .m3u_opening
            .choice()
            .is_some_and(|choice| !state.last_choice.has_later_than(choice))
    {
        Some("the disk")
    } else if crate::queue_resume::title_on_its_way(state)
        || library.is_some_and(|library| library.has_a_choice_on_its_way())
    {
        Some("Jellyfin")
    } else if state.launch_deadline.is_some() {
        Some("the link")
    } else {
        None
    }
}

pub(crate) fn close_current_media(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
) -> bool {
    // What is still on its way would begin by itself, maybe minutes later. Close is the later choice.
    let waits_for = what_is_waited_for(&state.borrow());
    if !has_loaded_media(state) {
        if let Some(waits_for) = waits_for {
            if crate::queue_resume::title_on_its_way(&state.borrow()) {
                state.borrow_mut().playlist.closed(); // it had stayed for that title
            }
            crate::playlist_ops::choose(state);
            status_toast.show(&format!("No longer waiting for {waits_for}"));
        }
        return waits_for.is_some();
    }

    save_current_progress(state);

    let result = {
        let state = state.borrow();
        state.mpv.as_ref().map(Mpv::stop)
    };

    match result {
        Some(Ok(())) | None => {
            crate::playlist_ops::choose(state);
            clear_loaded_media_state(state);
            if env::var_os("OKP_DEBUG_IDLE_RETURN_SMOKE").is_some() {
                eprintln!("idle-return-smoke: close-idle");
            }
            match waits_for {
                Some(waits_for) => {
                    status_toast.show(&format!("Media closed. No longer waiting for {waits_for}"));
                }
                None => status_toast.show("Media closed"),
            }
            true
        }
        Some(Err(error)) => {
            eprintln!("Failed to close media: {error}");
            status_toast.show("Could not close media");
            false
        }
    }
}

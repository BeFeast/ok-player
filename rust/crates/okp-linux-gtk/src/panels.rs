use super::*;

pub(crate) fn update_up_next_panel(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    chrome: &ChromeVisibility,
) {
    // The visual smoke hook owns the panel while it renders fixture rows, but it
    // must release the moment real media loads: a session that inherited the
    // `OKP_OPEN_SIDE_PANEL_ON_STARTUP` env var has to fall back to live data
    // instead of showing fixtures for the rest of the process.
    if controls.side_panel_preview_frozen.get() {
        let has_real_media = has_loaded_media_state(&state.borrow());
        if has_real_media {
            controls.side_panel_preview_frozen.set(false);
        } else {
            return;
        }
    }

    let snapshot = {
        let state = state.borrow();
        let has_media = has_loaded_media_state(&state);
        let chapters = state
            .mpv
            .as_ref()
            .map(Mpv::observed_chapters)
            .unwrap_or_default();
        let playback = state.mpv.as_ref().map(|mpv| mpv.observed_playback_state());
        let position = playback.and_then(|playback| playback.time_pos);
        let duration = playback
            .and_then(|playback| playback.duration)
            .filter(|value| value.is_finite() && *value > 0.0);
        // Detection state belongs to one media item: the shared detector resets it when
        // the source identity changes, so an unavailable result never leaks into the next file.
        let source_key =
            media_identity(state.current_file.as_deref(), state.current_url.as_deref());
        controls
            .chapter_detection
            .borrow_mut()
            .observe_source(has_media.then_some(source_key.as_deref()).flatten());
        // Only a local file carries persistent per-file bookmarks (streams are not
        // tracked, exactly as history keys off `current_file`).
        let bookmarks = state
            .current_file
            .as_ref()
            .map(|path| {
                state
                    .history
                    .named_bookmarks(&PlaylistItem::Local(path.clone()))
            })
            .unwrap_or_default();
        let source = has_media.then(|| media_source_kind(state.current_file.is_some()));
        let detection = controls.chapter_detection.borrow().state();
        // The poll runs every 200 ms: project again only when an input the view depends
        // on changed (the playhead matters only through its chapter and its presence).
        let key = ChaptersViewKey {
            source,
            current: current_chapter(&chapters, position),
            has_position: position.is_some_and(|pos| pos.is_finite() && pos >= 0.0),
            duration,
            chapters: chapters.clone(),
            bookmarks,
            private_session: state.private_session,
            detection,
        };
        let mut cache = controls.chapters_view_cache.borrow_mut();
        let chapters_view = match cache.as_ref() {
            Some((cached, view)) if *cached == key => view.clone(),
            _ => {
                let view = project_chapters_view(
                    source,
                    position,
                    duration,
                    &chapters,
                    &key.bookmarks,
                    key.private_session,
                    detection,
                );
                *cache = Some((key, view.clone()));
                view
            }
        };
        drop(cache);

        let queue_current = state.playlist.list().current_index().filter(|_| {
            state.playlist.list().current().is_some_and(|item| {
                item.is_current(state.current_file.as_deref(), state.current_url.as_deref())
            })
        });
        let queue_next =
            queue_current.and_then(|_| state.playlist.list().auto_advance_target_index());

        SidePanelSnapshot {
            has_media,
            current_file: state.current_file.clone(),
            current_url: state.current_url.clone(),
            current_title: has_media
                .then(|| current_media_title(&state))
                .filter(|title| !title.is_empty()),
            playlist: state.playlist.list().items().to_vec(),
            titled_queue: titled_queue(&state),
            queue_current,
            queue_next,
            chapters,
            duration,
            chapters_view,
            ab_loop: state.ab_loop,
        }
    };

    apply_side_panel_snapshot(controls, state, chrome, snapshot);
}

/// Up Next with the names of its rows, when they have others than their files or addresses.
pub(crate) fn titled_queue(state: &PlayerState) -> Option<okp_session::queue::QueueView> {
    let playlist = &state.playlist;
    let current_title = state.current_url.as_deref().and_then(|url| {
        (crate::nfo_title::uses_direct_web_title(state, url)
            && matches!(playlist.list().current(), Some(PlaylistItem::Url(current)) if current == url))
        .then(|| current_media_title(state))
    });
    (current_title.is_some() || playlist.has_entry_titles())
        .then(|| playlist.queue_view(current_title.as_deref()))
}

fn apply_side_panel_snapshot(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    chrome: &ChromeVisibility,
    snapshot: SidePanelSnapshot,
) {
    {
        let mut state = state.borrow_mut();
        if state.chapters_snapshot != snapshot.chapters {
            state.chapters_snapshot = snapshot.chapters.clone();
        }
    }

    // The length the seek scale is (or will be) ranged to. Timeline marks past the end
    // are dropped so a stray chapter/bookmark can't collapse onto the right handle; a
    // non-positive value means the duration is not known yet.
    let media_duration = snapshot.duration.unwrap_or(0.0);

    controls.chapters_button.set_sensitive(snapshot.has_media);
    controls.up_next_button.set_sensitive(snapshot.has_media);
    if !snapshot.has_media {
        controls.up_next_button.remove_css_class("is-selected");
        set_side_panel_user_visible(
            &controls.up_next_revealer,
            &controls.side_panel_fade_revealer,
            &controls.chapters_button,
            &controls.side_panel_user_visible,
            &controls.side_panel_pinned,
            chrome,
            false,
        );
        controls.side_panel_snapshot.replace(snapshot);
        controls.side_panel_actions.borrow_mut().clear();
        update_timeline_marks(
            &controls.timeline_rail,
            &[],
            &[],
            &[],
            AbLoopState::default(),
            0.0,
        );
        clear_list_box(&controls.up_next_list);
        controls.up_next.clear();
        return;
    }

    let panel_visible = controls.side_panel_user_visible.get();
    let current_mode = controls.side_panel_mode.get();
    if panel_visible && current_mode == SidePanelMode::Chapters {
        controls.chapters_button.add_css_class("is-selected");
    } else {
        controls.chapters_button.remove_css_class("is-selected");
    }
    if panel_visible && current_mode == SidePanelMode::UpNext {
        controls.up_next_button.add_css_class("is-selected");
    } else {
        controls.up_next_button.remove_css_class("is-selected");
    }

    let previous_snapshot = controls.side_panel_snapshot.borrow().clone();
    request_chapter_thumbnail_warm(controls, state, &snapshot);

    if previous_snapshot == snapshot {
        return;
    }

    if panel_visible
        && !controls.side_panel_manual_mode.get()
        && !snapshot_has_chapter_surface(&previous_snapshot)
        && snapshot_has_chapter_surface(&snapshot)
    {
        controls.side_panel_mode.set(SidePanelMode::Chapters);
    }

    controls.side_panel_snapshot.replace(snapshot.clone());
    update_snapshot_timeline_marks(controls, &snapshot, media_duration);

    let mode = controls.side_panel_mode.get();
    update_side_panel_tab_state(&controls.chapters_tab, &controls.up_next_tab, mode);
    clear_list_box(&controls.up_next_list);
    let mut actions = Vec::new();

    match mode {
        SidePanelMode::Chapters => {
            render_chapters_panel(controls, state, &snapshot, &mut actions);
            controls
                .side_panel_stack
                .set_visible_child_name(SIDE_PANEL_PAGE_CHAPTERS);
        }
        SidePanelMode::UpNext => render_playlist_panel(controls, &snapshot),
    }

    controls.side_panel_actions.replace(actions);
}

/// Everything the projected Chapters view depends on, so the poll can skip an unchanged
/// projection.
#[derive(Clone, PartialEq)]
pub(crate) struct ChaptersViewKey {
    source: Option<SourceKind>,
    current: Option<usize>,
    has_position: bool,
    duration: Option<f64>,
    chapters: Vec<Chapter>,
    bookmarks: Vec<(f64, Option<String>)>,
    private_session: bool,
    detection: chapter_math::ChapterDetection,
}

fn current_chapter(chapters: &[Chapter], position: Option<f64>) -> Option<usize> {
    let position = position.filter(|value| value.is_finite())?;
    let times = chapters
        .iter()
        .map(|chapter| chapter.time)
        .collect::<Vec<_>>();
    chapter_math::current_index(&times, position, chapter_math::DEFAULT_EPSILON)
}

/// A lossless identity for the loaded media (a path's bytes, not a lossy UTF-8 copy, so
/// two files whose names differ only in invalid bytes stay distinct).
pub(crate) fn media_identity(file: Option<&Path>, url: Option<&str>) -> Option<String> {
    file.map(|path| format!("{:?}", path.as_os_str()))
        .or_else(|| url.map(str::to_owned))
}

/// The kind of the loaded media for the shared chapters projection.
pub(crate) fn media_source_kind(local_file: bool) -> SourceKind {
    if local_file {
        SourceKind::Local
    } else {
        SourceKind::Url
    }
}

/// The Chapters panel for what mpv reports, projected by okp-session (the shared rules and
/// copy); the shell only renders the result.
pub(crate) fn project_chapters_view(
    source: Option<SourceKind>,
    position: Option<f64>,
    duration: Option<f64>,
    chapters: &[Chapter],
    bookmarks: &[(f64, Option<String>)],
    private_session: bool,
    detection: chapter_math::ChapterDetection,
) -> ChaptersView {
    let chapters = chapters
        .iter()
        .map(|chapter| SessionChapter {
            index: chapter.index,
            time: chapter.time,
            title: chapter.title.clone(),
        })
        .collect::<Vec<_>>();
    ChaptersView::from_input(&ChaptersInput {
        source,
        active: source.is_some(),
        time_pos: position,
        duration,
        chapters: &chapters,
        bookmarks,
        private_session,
        detection,
    })
}

/// Chapter, interval and bookmark ticks on the timeline, from the projected view.
pub(crate) fn update_snapshot_timeline_marks(
    controls: &Controls,
    snapshot: &SidePanelSnapshot,
    duration: f64,
) {
    let view = &snapshot.chapters_view;
    let chapters = view.chapters.iter().map(|row| row.time).collect::<Vec<_>>();
    let intervals = view.markers.iter().map(|row| row.time).collect::<Vec<_>>();
    let bookmarks = view
        .bookmarks
        .iter()
        .map(|row| row.time)
        .collect::<Vec<_>>();
    update_timeline_marks(
        &controls.timeline_rail,
        &chapters,
        &intervals,
        &bookmarks,
        snapshot.ab_loop,
        duration,
    );
}

pub(crate) fn render_chapters_panel(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    snapshot: &SidePanelSnapshot,
    actions: &mut Vec<SidePanelAction>,
) {
    let mut view = snapshot.chapters_view.clone();
    let player = state.borrow();
    if snapshot.current_file.is_some() {
        view.attach_thumbnails(|row| {
            player
                .chapter_thumbnails
                .get(&row.index)
                .and_then(|(path, _)| path.as_ref())
                .map(|path| path.to_string_lossy().into_owned())
        });
    }
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
        && let Ok(json) = serde_json::to_string(&view)
    {
        // What the panel renders, exactly as okp-session projected it, for Xvfb smokes.
        eprintln!("interaction: chapters-panel={json}");
    }
    if let Some(heading) = view.chapters_heading.as_deref() {
        // Embedded metadata remains the authoritative, read-only chapter spine.
        controls.up_next_list.append(&panel_heading_row(heading));
        actions.push(SidePanelAction::None);

        for row in &view.chapters {
            let has_board = player.storyboard.is_some() && !player.private_session;
            let local = player
                .chapter_thumbnails
                .get(&row.index)
                .map(|(_, texture)| texture);
            let remote = chapter_frame(&player, row.time).and_then(jpeg_texture);
            controls.up_next_list.append(&chapter_row_with_texture(
                row,
                local.or(remote.as_ref()),
                has_board,
            ));
            actions.push(SidePanelAction::Chapter(row.time));
        }
    }
    drop(player);
    // The explicit detection action sits above the interval list so it remains visible at
    // the initial scroll position even when the fallback reaches its marker cap.
    render_detect_chapters_section(controls, &view, actions);
    render_interval_section(controls, &view, actions);

    // Bookmarks live alongside the file's own chapters but stay in their own section so
    // the read-only chapter spine (navigation, thumbnails, current-state) is untouched.
    // Only a local file can carry persistent bookmarks, so a stream shows no section.
    if view.bookmarks_supported {
        render_bookmarks_section(controls, state, &view, actions);
    }
}

pub(crate) fn snapshot_has_chapter_surface(snapshot: &SidePanelSnapshot) -> bool {
    !snapshot.chapters_view.chapters.is_empty() || !snapshot.chapters_view.markers.is_empty()
}

pub(crate) fn render_interval_section(
    controls: &Controls,
    view: &ChaptersView,
    actions: &mut Vec<SidePanelAction>,
) {
    if let Some(message) = view.empty_message.as_deref() {
        controls.up_next_list.append(&panel_empty_row(message));
        actions.push(SidePanelAction::None);
    }
    let Some(heading) = view.markers_heading.as_deref() else {
        return;
    };
    controls.up_next_list.append(&panel_heading_row(heading));
    actions.push(SidePanelAction::None);
    if let Some(caption) = view.markers_caption.as_deref() {
        controls.up_next_list.append(&panel_caption_row(caption));
        actions.push(SidePanelAction::None);
    }

    for marker in &view.markers {
        controls.up_next_list.append(&interval_row(marker));
        actions.push(SidePanelAction::Chapter(marker.time));
    }
}

pub(crate) fn render_detect_chapters_section(
    controls: &Controls,
    view: &ChaptersView,
    actions: &mut Vec<SidePanelAction>,
) {
    let Some(detection) = view.detection.as_ref() else {
        return;
    };
    controls
        .up_next_list
        .append(&panel_heading_row(&detection.heading));
    actions.push(SidePanelAction::None);

    if detection.can_detect {
        controls
            .up_next_list
            .append(&detect_chapters_row(detection));
        actions.push(SidePanelAction::DetectChapters);
    } else {
        controls
            .up_next_list
            .append(&detection_status_row(&detection.title));
        actions.push(SidePanelAction::None);
    }
}

/// The user's own position bookmarks: a heading, the always-present "add at the current
/// position" affordance, then one row per saved mark (tap to jump, trash to remove).
pub(crate) fn render_bookmarks_section(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    view: &ChaptersView,
    actions: &mut Vec<SidePanelAction>,
) {
    if let Some(heading) = view.bookmarks_heading.as_deref() {
        controls.up_next_list.append(&panel_heading_row(heading));
        actions.push(SidePanelAction::None);
    }

    for row in &view.bookmarks {
        controls.up_next_list.append(&bookmark_row(
            row,
            Rc::clone(state),
            Rc::clone(&controls.status_toast),
        ));
        // A bookmark row seeks on activation, exactly like a chapter row.
        actions.push(SidePanelAction::Chapter(row.time));
    }

    controls.up_next_list.append(&add_bookmark_row());
    actions.push(SidePanelAction::AddBookmark);
}

/// The "Add bookmark at current position" affordance row. Activation is dispatched
/// through [`SidePanelAction::AddBookmark`] by the list's row-activated handler, so this
/// only needs to render — keeping it a plain (state-free) widget the poll can rebuild.
pub(crate) fn add_bookmark_row() -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-up-next-row");
    row.add_css_class("okp-add-bookmark-row");
    row.set_selectable(false);
    row.set_tooltip_text(Some("Save a bookmark at the current position"));

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row_box.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-list-add-symbolic");
    icon.add_css_class("okp-add-bookmark-icon");
    icon.set_pixel_size(16);
    icon.set_valign(gtk::Align::Center);

    let label = gtk::Label::new(Some("Add bookmark at current position"));
    label.add_css_class("okp-up-next-file");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);

    row_box.append(&icon);
    row_box.append(&label);
    row.set_child(Some(&row_box));
    row
}

pub(crate) fn bookmark_row(
    bookmark: &BookmarkRow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-up-next-row");
    row.add_css_class("okp-bookmark-row");
    row.set_selectable(false);
    row.set_tooltip_text(Some("Jump to bookmark"));

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row_box.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-user-bookmarks-symbolic");
    icon.add_css_class("okp-bookmark-icon");
    icon.set_pixel_size(15);
    icon.set_valign(gtk::Align::Center);

    let label_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    label_box.set_hexpand(true);
    label_box.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(Some(&bookmark.title));
    title.add_css_class("okp-up-next-file");
    title.set_xalign(0.0);
    title.set_ellipsize(pango::EllipsizeMode::End);

    let marker = gtk::Label::new(Some(&bookmark.time_label));
    marker.add_css_class("okp-up-next-marker");
    marker.set_xalign(0.0);

    label_box.append(&title);
    label_box.append(&marker);

    let remove = playlist_action_button("okp-list-remove-symbolic", "Remove bookmark");
    let time = bookmark.time;
    remove.connect_clicked(move |_| {
        remove_bookmark_at(&state, &status_toast, time);
    });

    row_box.append(&icon);
    row_box.append(&label_box);
    row_box.append(&remove);
    row.set_child(Some(&row_box));
    row
}

/// GTK lays out the heading, wrapped titles and current marker at different
/// heights. Use the list's allocated rows rather than assuming a row height.
fn visible_chapter_times(list: &gtk::ListBox, actions: &[SidePanelAction]) -> Option<(f64, f64)> {
    let scroller = list
        .ancestor(gtk::ScrolledWindow::static_type())?
        .downcast::<gtk::ScrolledWindow>()
        .ok()?;
    let scroll = scroller.vadjustment();
    if scroll.page_size() <= 0.0 {
        return None;
    }
    let first = list.row_at_y(scroll.value().floor() as i32)?.index() as usize;
    let bottom = (scroll.value() + scroll.page_size()).ceil() as i32 - 1;
    let end = list
        .row_at_y(bottom)
        .map_or(actions.len(), |row| row.index() as usize + 1);
    let mut times = actions
        .get(first..end)?
        .iter()
        .filter_map(|action| match action {
            SidePanelAction::Chapter(time) => Some(*time),
            _ => None,
        });
    let start = times.next()?;
    Some((start, times.next_back().unwrap_or(start)))
}

fn retain_chapter_frame(state: &mut PlayerState, key: i64, jpeg: Vec<u8>) {
    state.storyboard_frames.insert(key, jpeg);
    if state.storyboard_frames.len() > okp_core::youtube_storyboard::MAX_FRAMES {
        let anchor = state.storyboard_window.map_or(key, |(first, last)| {
            thumbnails::chapter_time_key(first.midpoint(last))
        });
        if let Some(furthest) = state
            .storyboard_frames
            .keys()
            .copied()
            .max_by_key(|timestamp| timestamp.abs_diff(anchor))
        {
            state.storyboard_frames.remove(&furthest);
        }
    }
}

/// Whether the chapters have pictures that live in memory. Those of a page come from its server,
/// which a private session does not ask.
fn shows_chapter_frames(state: &PlayerState) -> bool {
    !state.private_session || state.current_file.is_some()
}

fn chapter_frame(state: &PlayerState, time: f64) -> Option<&[u8]> {
    shows_chapter_frames(state)
        .then(|| lookup_storyboard_frame(&state.storyboard_frames, time))
        .flatten()
}

pub(crate) fn drain_thumbnail_events(controls: &Controls, state: &Rc<RefCell<PlayerState>>) {
    let mut dirty = false;
    let events: Vec<_> = controls.thumbnail_events.borrow().try_iter().collect();
    for event in events {
        match event {
            thumbnails::ThumbnailEvent::ChapterReady {
                generation,
                request,
                index,
                cached,
                jpeg,
            } => {
                let mut player = state.borrow_mut();
                if player.source_generation == generation
                    && player.chapter_thumbnail_request == request
                    && player.thumbnail_request_key.is_some()
                    && let Some(texture) = jpeg_texture(&jpeg)
                {
                    player.chapter_thumbnails.insert(index, (cached, texture));
                    dirty = true;
                }
            }
            thumbnails::ThumbnailEvent::StoryboardBatch { generation, frames } => {
                let mut state = state.borrow_mut();
                if state.source_generation == generation && shows_chapter_frames(&state) {
                    for (key, jpeg) in frames {
                        retain_chapter_frame(&mut state, key, jpeg);
                    }
                    // On a tall display one viewport may span multiple batches.
                    // Continue only when a request actually supplied new frames.
                    state.storyboard_fetch_started = false;
                    dirty = true;
                }
            }
        }
    }
    if dirty {
        controls
            .side_panel_snapshot
            .replace(SidePanelSnapshot::default());
    }
    controls
        .seek_hover_preview
        .sync_frames(crate::controls::seek_hover_source(&state.borrow()));
}

fn request_storyboard_page(
    state: &mut PlayerState,
    range: (f64, f64),
) -> Option<(
    okp_core::youtube_storyboard::Storyboard,
    u64,
    Arc<std::sync::atomic::AtomicBool>,
)> {
    let board = state.storyboard.as_ref()?;
    // A worker owns the second reference to its cancellation token. Polling
    // again after it finishes picks up any intervening scroll without creating
    // a thread per scroll event or retrying a failed download on every tick.
    if state.private_session
        || (state.storyboard_fetch_started && state.storyboard_window == Some(range))
        || state
            .storyboard_cancel
            .as_ref()
            .is_some_and(|token| Arc::strong_count(token) > 1)
    {
        return None;
    }
    state.storyboard_fetch_started = true;
    state.storyboard_window = Some(range);
    let request = board.visible_chapters(range.0, range.1, |time| {
        state
            .storyboard_frames
            .contains_key(&thumbnails::chapter_time_key(time))
    })?;
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    state.storyboard_cancel = Some(Arc::clone(&cancel));
    Some((request, state.source_generation, cancel))
}

pub(crate) fn request_chapter_thumbnail_warm(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    snapshot: &SidePanelSnapshot,
) {
    if snapshot.chapters.is_empty() {
        return;
    }
    let Some(media_path) = snapshot.current_file.as_ref() else {
        if !controls.side_panel_user_visible.get()
            || controls.side_panel_mode.get() != SidePanelMode::Chapters
        {
            return;
        }
        let Some(range) = visible_chapter_times(
            &controls.up_next_list,
            &controls.side_panel_actions.borrow(),
        ) else {
            return;
        };
        let job = request_storyboard_page(&mut state.borrow_mut(), range);
        if let Some((storyboard, generation, cancel)) = job {
            let sender = controls.thumbnail_sender.clone();
            std::thread::spawn(move || {
                storyboard.fetch_jpegs(
                    || !cancel.load(std::sync::atomic::Ordering::Acquire),
                    |batch| {
                        let frames = batch
                            .into_iter()
                            .map(|(time, jpeg)| (thumbnails::chapter_time_key(time), jpeg))
                            .collect();
                        let _ = sender.send(thumbnails::ThumbnailEvent::StoryboardBatch {
                            generation,
                            frames,
                        });
                    },
                );
            });
        }
        return;
    };

    crate::playlist_ops::keep_pictures_with_history(&mut state.borrow_mut());
    let key = thumbnails::request_key(media_path, &snapshot.chapters);
    let should_start = {
        let mut state = state.borrow_mut();
        if state.thumbnail_request_key.as_deref() == Some(key.as_str()) {
            false
        } else {
            state.thumbnail_request_key = Some(key.clone());
            true
        }
    };

    if should_start {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = {
            let mut state = state.borrow_mut();
            if let Some(last) = state.storyboard_cancel.replace(Arc::clone(&cancel)) {
                last.store(true, std::sync::atomic::Ordering::Release);
            }
            state.chapter_thumbnails.clear();
            state.chapter_thumbnail_request += 1;
            thumbnails::ChapterThumbnailJob {
                generation: state.source_generation,
                request: state.chapter_thumbnail_request,
                cancel,
            }
        };
        thumbnails::warm_chapter_thumbnails(
            media_path.clone(),
            snapshot.chapters.clone(),
            job,
            controls.thumbnail_sender.clone(),
        );
    }
}

pub(crate) fn lookup_storyboard_frame(frames: &HashMap<i64, Vec<u8>>, time: f64) -> Option<&[u8]> {
    if frames.is_empty() || !time.is_finite() || time < 0.0 {
        return None;
    }
    let target = thumbnails::chapter_time_key(time);
    if let Some(exact) = frames.get(&target) {
        return Some(exact.as_slice());
    }
    const TOLERANCE_MS: i64 = 2500;
    frames
        .iter()
        .filter_map(|(&key, bytes)| {
            let delta = (key - target).abs();
            (delta <= TOLERANCE_MS).then_some((delta, bytes.as_slice()))
        })
        .min_by_key(|(delta, _)| *delta)
        .map(|(_, bytes)| bytes)
}

pub(crate) fn update_timeline_marks(
    rail: &TimelineRail,
    chapters: &[f64],
    intervals: &[f64],
    bookmarks: &[f64],
    ab_loop: AbLoopState,
    duration: f64,
) {
    let marks = timeline_marks(chapters, intervals, bookmarks, ab_loop, duration);
    rail.set_marks(marks);
}

pub(crate) fn timeline_marks(
    chapters: &[f64],
    intervals: &[f64],
    bookmarks: &[f64],
    ab_loop: AbLoopState,
    duration: f64,
) -> Vec<TimelineMark> {
    let mut marks = chapters
        .iter()
        .map(|&time| TimelineMark {
            time,
            kind: TimelineMarkKind::Chapter,
        })
        .filter(|mark| timeline_mark_in_range(mark.time, duration))
        .collect::<Vec<_>>();

    marks.extend(
        intervals
            .iter()
            .copied()
            .filter(|time| timeline_mark_in_range(*time, duration))
            .map(|time| TimelineMark {
                time,
                kind: TimelineMarkKind::Interval,
            }),
    );

    marks.extend(
        bookmarks
            .iter()
            .copied()
            .filter(|time| timeline_mark_in_range(*time, duration))
            .map(|time| TimelineMark {
                time,
                kind: TimelineMarkKind::Bookmark,
            }),
    );

    use okp_core::ab_loop::{AbLoopMarkKind, AbLoopPoints};
    use okp_session::seek_details::AbLoopView;

    let view = AbLoopView::project(AbLoopPoints::new(ab_loop.a, ab_loop.b), Some(duration));
    marks.extend(view.markers.into_iter().map(|marker| TimelineMark {
        time: marker.time,
        kind: match marker.kind {
            AbLoopMarkKind::Start => TimelineMarkKind::AbStart,
            AbLoopMarkKind::End => TimelineMarkKind::AbEnd,
            AbLoopMarkKind::Combined => TimelineMarkKind::AbLoop,
        },
    }));
    marks
}

/// Whether a chapter or bookmark tick belongs on the timeline: it must be finite and
/// sit strictly inside the media, so a mark on the very start handle (`<= 0.0`) or at
/// or past the end (`>= duration`) is dropped rather than piling onto a handle. A
/// non-positive `duration` means the length is not known yet, so the upper bound is
/// skipped and the mark is kept until the real duration arrives.
fn timeline_mark_in_range(time: f64, duration: f64) -> bool {
    time.is_finite() && time > 0.0 && (duration <= 0.0 || time < duration)
}

pub(crate) fn panel_heading_row(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-panel-heading-row");
    row.set_activatable(false);
    row.set_selectable(false);

    // The session names sections in capitals for every shell; this one reads them in
    // sentence case, like the rest of its words.
    let label = gtk::Label::new(Some(&okp_core::shell_layout::sentence_case(text)));
    label.add_css_class("okp-panel-heading");
    label.set_xalign(0.0);
    row.set_child(Some(&label));
    row
}

pub(crate) fn panel_caption_row(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-panel-caption-row");
    row.set_activatable(false);
    row.set_selectable(false);

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-panel-caption");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    row.set_child(Some(&label));
    row
}

pub(crate) fn panel_empty_row(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-panel-empty-row");
    row.set_activatable(false);
    row.set_selectable(false);

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-panel-empty");
    label.set_wrap(true);
    label.set_justify(gtk::Justification::Center);
    label.set_xalign(0.5);
    row.set_child(Some(&label));
    row
}

pub(crate) fn interval_row(marker: &IntervalMarkerRow) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-up-next-row");
    row.add_css_class("okp-interval-row");
    row.set_selectable(false);
    row.set_tooltip_text(Some("Jump to this interval marker"));

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row_box.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-media-seek-forward-symbolic");
    icon.add_css_class("okp-interval-icon");
    icon.set_pixel_size(15);
    icon.set_valign(gtk::Align::Center);

    let label_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    label_box.set_hexpand(true);
    label_box.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(Some(&marker.title));
    title.add_css_class("okp-up-next-file");
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);

    let time = gtk::Label::new(Some(&marker.time_label));
    time.add_css_class("okp-up-next-marker");
    time.set_xalign(0.0);

    label_box.append(&title);
    label_box.append(&time);
    row_box.append(&icon);
    row_box.append(&label_box);
    row.set_child(Some(&row_box));
    row
}

pub(crate) fn detect_chapters_row(detection: &DetectionRow) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-up-next-row");
    row.add_css_class("okp-detect-row");
    row.set_selectable(false);
    row.set_tooltip_text(Some("Scan the video for scene changes"));

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row_box.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-system-search-symbolic");
    icon.add_css_class("okp-detect-icon");
    icon.set_pixel_size(16);
    icon.set_valign(gtk::Align::Center);

    let label_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    label_box.set_hexpand(true);
    label_box.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(Some(&detection.title));
    title.add_css_class("okp-up-next-file");
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    label_box.append(&title);

    if let Some(text) = detection.subtitle.as_deref() {
        let subtitle = gtk::Label::new(Some(text));
        subtitle.add_css_class("okp-detect-subtitle");
        subtitle.set_xalign(0.0);
        subtitle.set_wrap(true);
        subtitle.set_wrap_mode(pango::WrapMode::WordChar);
        subtitle.set_lines(2);
        subtitle.set_ellipsize(pango::EllipsizeMode::End);
        label_box.append(&subtitle);
    }
    row_box.append(&icon);
    row_box.append(&label_box);
    row.set_child(Some(&row_box));
    row
}

pub(crate) fn detection_status_row(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-detect-status-row");
    row.set_activatable(false);
    row.set_selectable(false);

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row_box.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-dialog-information-symbolic");
    icon.add_css_class("okp-detect-status-icon");
    icon.set_pixel_size(14);
    icon.set_valign(gtk::Align::Center);

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-detect-status");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);

    row_box.append(&icon);
    row_box.append(&label);
    row.set_child(Some(&row_box));
    row
}

/// Chapter thumbnail size in the drawer, 16:9.
pub(crate) const CHAPTER_THUMB_WIDTH: i32 = 112;
pub(crate) const CHAPTER_THUMB_HEIGHT: i32 = 63;

fn jpeg_texture(bytes: &[u8]) -> Option<gdk::Texture> {
    gdk::Texture::from_bytes(&glib::Bytes::from(bytes)).ok()
}

#[cfg(test)]
fn chapter_row(
    chapter: &ChapterRow,
    storyboard_jpeg: Option<&[u8]>,
    reserve_thumbnail: bool,
) -> gtk::ListBoxRow {
    let texture = storyboard_jpeg.and_then(jpeg_texture);
    chapter_row_with_texture(chapter, texture.as_ref(), reserve_thumbnail)
}

fn chapter_row_with_texture(
    chapter: &ChapterRow,
    texture: Option<&gdk::Texture>,
    reserve_thumbnail: bool,
) -> gtk::ListBoxRow {
    let is_current = chapter.is_current;
    let row = gtk::ListBoxRow::new();
    row.add_css_class("okp-up-next-row");
    row.add_css_class("okp-chapter-row");
    row.set_selectable(false);
    row.set_focus_on_click(false);
    if is_current {
        row.add_css_class("is-current");
    }

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row_box.set_hexpand(true);

    let picture = if let Some(texture) = texture {
        Some(gtk::Picture::for_paintable(texture))
    } else if reserve_thumbnail {
        // Keep the viewport stable while JPEGs arrive and older frames are evicted.
        Some(gtk::Picture::new())
    } else {
        None
    };

    if let Some(picture) = picture {
        // Film layout: a fixed 16:9 thumbnail with the timestamp pill bottom-right and the
        // title beside it. The picture fills an unmeasured overlay over an empty base of the
        // thumbnail's size, so neither the file's resolution nor a tall wrapped title can
        // change one row's thumbnail relative to the others.
        let thumb_overlay = gtk::Overlay::new();
        thumb_overlay.add_css_class("okp-chapter-thumb");
        let base = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        base.set_size_request(CHAPTER_THUMB_WIDTH, CHAPTER_THUMB_HEIGHT);
        thumb_overlay.set_child(Some(&base));
        thumb_overlay.set_halign(gtk::Align::Start);
        thumb_overlay.set_valign(gtk::Align::Center);
        thumb_overlay.set_hexpand(false);
        thumb_overlay.set_vexpand(false);
        thumb_overlay.set_overflow(gtk::Overflow::Hidden);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_target(false);
        thumb_overlay.add_overlay(&picture);

        let time_badge = gtk::Label::new(Some(&chapter.time_label));
        time_badge.add_css_class("okp-chapter-time-badge");
        time_badge.set_halign(gtk::Align::End);
        time_badge.set_valign(gtk::Align::End);
        time_badge.set_margin_end(4);
        time_badge.set_margin_bottom(4);
        time_badge.set_can_target(false);
        thumb_overlay.add_overlay(&time_badge);
        row_box.append(&thumb_overlay);

        let text_col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text_col.set_hexpand(true);
        text_col.set_valign(gtk::Align::Center);

        let title = gtk::Label::new(Some(&chapter.title));
        title.add_css_class("okp-up-next-file");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_tooltip_text(Some(&chapter.title));
        // The drawer is wide enough for real titles: wrap every word, never cut the end.
        text_col.append(&title);

        if is_current {
            let now_label = gtk::Label::new(Some("Now playing"));
            now_label.add_css_class("okp-chapter-now-label");
            now_label.set_xalign(0.0);
            now_label.set_halign(gtk::Align::Start);
            text_col.append(&now_label);
        }
        row_box.append(&text_col);
    } else {
        // Text layout: compact index, full-width word-wrapped title, right-aligned time.
        let index_label = gtk::Label::new(Some(&(chapter.index + 1).to_string()));
        index_label.add_css_class("okp-chapter-index");
        index_label.set_width_chars(2);
        index_label.set_xalign(1.0);
        index_label.set_valign(gtk::Align::Center);
        row_box.append(&index_label);

        let title = gtk::Label::new(Some(&chapter.title));
        title.add_css_class("okp-up-next-file");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_tooltip_text(Some(&chapter.title));

        let time = gtk::Label::new(Some(&chapter.time_label));
        time.add_css_class("okp-up-next-marker");
        time.set_xalign(1.0);
        time.set_valign(gtk::Align::Center);

        row_box.append(&title);
        row_box.append(&time);
    }
    row.set_child(Some(&row_box));
    row
}

/// A small accent pill used to flag the now-playing chapter or queue item.
pub(crate) fn now_playing_badge(text: &str) -> gtk::Label {
    let badge = gtk::Label::new(Some(text));
    badge.add_css_class("okp-now-badge");
    badge.set_valign(gtk::Align::Center);
    badge
}

/// A quieter pill used to flag the item that plays next in the queue.
pub(crate) fn up_next_badge(text: &str) -> gtk::Label {
    let badge = gtk::Label::new(Some(text));
    badge.add_css_class("okp-next-badge");
    badge.set_valign(gtk::Align::Center);
    badge
}

pub(crate) fn clear_list_box(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

pub(crate) fn playlist_menu_action(icon_name: &str, label: &str, sensitive: bool) -> gtk::Button {
    let button = menu_action_button(icon_name, label);
    button.add_css_class("okp-up-next-menu-action");
    button.set_sensitive(sensitive);
    button
}

/// A flat popover-menu action: a leading icon and its text. GtkButton's `icon-name` and
/// `label` each replace the button's single child, so setting both kept only the text; the
/// pair needs an explicit child layout (#807).
pub(crate) fn menu_action_button(icon_name: &str, label: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.add_css_class("okp-menu-action-content");
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.add_css_class("okp-menu-action-icon");
    icon.set_pixel_size(16);
    icon.set_valign(gtk::Align::Center);
    let text = gtk::Label::new(Some(label));
    text.add_css_class("okp-menu-action-label");
    text.set_xalign(0.0);
    text.set_hexpand(true);
    content.append(&icon);
    content.append(&text);

    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.set_has_frame(false);
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

/// A leading glyph that tells a local file apart from a stream URL, so the
/// queue reads its source at a glance instead of only from the file name.
pub(crate) fn playlist_row_icon(item: &PlaylistItem) -> gtk::Image {
    let icon_name = match item {
        PlaylistItem::Local(_) => "okp-video-x-generic-symbolic",
        PlaylistItem::Url(_) => "okp-network-server-symbolic",
    };
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.add_css_class("okp-up-next-source-icon");
    icon.set_pixel_size(14);
    icon.set_valign(gtk::Align::Center);
    icon
}

pub(crate) fn playlist_drag_handle() -> gtk::Box {
    let handle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    handle.add_css_class("okp-up-next-drag-handle");
    handle.set_tooltip_text(Some("Drag to reorder"));
    handle.set_valign(gtk::Align::Center);
    handle.set_can_target(true);

    let icon = gtk::Image::from_icon_name("okp-list-drag-handle-symbolic");
    icon.add_css_class("okp-up-next-drag-handle-icon");
    handle.append(&icon);

    handle
}

pub(crate) fn playlist_action_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon_name);
    button.add_css_class("okp-up-next-action-button");
    button.set_has_frame(false);
    button.set_tooltip_text(Some(tooltip));
    button
}

/// Project a fixture's Chapters panel the way the live poll does, with the playhead inside
/// `current_chapter` when given.
pub(crate) fn sample_chapters_view(
    snapshot: &SidePanelSnapshot,
    current_chapter: Option<usize>,
    bookmarks: &[f64],
    detection: chapter_math::ChapterDetection,
) -> ChaptersView {
    let bookmarks = bookmarks
        .iter()
        .map(|&time| (time, None))
        .collect::<Vec<_>>();
    let position = current_chapter
        .and_then(|index| snapshot.chapters.get(index))
        .map(|chapter| chapter.time + 1.0);
    project_chapters_view(
        snapshot
            .has_media
            .then(|| media_source_kind(snapshot.current_file.is_some())),
        position,
        snapshot.duration,
        &snapshot.chapters,
        &bookmarks,
        false,
        detection,
    )
}

/// Representative Chapters/Up Next content used by the visual smoke hook
/// (`OKP_OPEN_SIDE_PANEL_ON_STARTUP`). Fixture data only — the live panel always
/// renders from `Mpv::observed_chapters` and the loaded playlist. It exercises the
/// current-chapter state, a long chapter name that must ellipsize, and a queue
/// whose current item sits in the middle so the played-behind, now-playing, and
/// next rows — plus a mix of local files and a stream URL — are all covered.
pub(crate) fn side_panel_preview_sample() -> SidePanelSnapshot {
    let chapter = |index: i64, time: f64, title: &str| Chapter {
        index,
        time,
        title: Some(title.to_owned()),
    };
    let chapters = vec![
        chapter(0, 0.0, "Cold Open"),
        chapter(1, 312.0, "Main Titles"),
        chapter(
            2,
            933.0,
            "The Long Walk Home — a chapter title long enough to prove it ellipsizes",
        ),
        chapter(3, 1780.0, "The Confrontation"),
        chapter(4, 2540.0, "Resolution & End Credits"),
    ];
    let current_file = PathBuf::from("/media/films/Bonus — Behind the Scenes Featurette.mkv");
    let playlist = vec![
        PlaylistItem::Local(PathBuf::from(
            "/media/films/Feature Presentation (2024).mkv",
        )),
        PlaylistItem::Local(current_file.clone()),
        PlaylistItem::Url("https://stream.example.com/live/channel-one.m3u8".to_owned()),
        PlaylistItem::Local(PathBuf::from(
            "/media/films/Closing Short — A Director's Note.mkv",
        )),
    ];

    let mut sample = SidePanelSnapshot {
        has_media: true,
        current_file: Some(current_file),
        current_url: None,
        current_title: None,
        playlist,
        titled_queue: None,
        queue_current: Some(1),
        queue_next: Some(2),
        chapters,
        duration: Some(2705.0),
        chapters_view: ChaptersView::default(),
        ab_loop: AbLoopState::default(),
    };
    // A couple of user bookmarks so the Bookmarks section (heading, the add row and
    // saved marks) is exercised by the visual smoke shot.
    sample.chapters_view = sample_chapters_view(
        &sample,
        Some(2),
        &[468.0, 1180.0],
        chapter_math::ChapterDetection::default(),
    );
    sample
}

pub(crate) fn side_panel_bookmarks_sample() -> SidePanelSnapshot {
    let mut sample = side_panel_preview_sample();
    sample.chapters.truncate(2);
    sample.chapters_view = sample_chapters_view(
        &sample,
        Some(1),
        &[468.0, 1180.0, 2112.0],
        chapter_math::ChapterDetection::default(),
    );
    sample
}

pub(crate) fn side_panel_empty_chapters_sample() -> SidePanelSnapshot {
    let current_file = PathBuf::from("/media/films/Unchaptered Feature.mkv");
    let mut sample = SidePanelSnapshot {
        has_media: true,
        current_file: Some(current_file.clone()),
        current_url: None,
        current_title: None,
        playlist: vec![PlaylistItem::Local(current_file)],
        titled_queue: None,
        queue_current: Some(0),
        queue_next: None,
        chapters: Vec::new(),
        duration: None,
        chapters_view: ChaptersView::default(),
        ab_loop: AbLoopState::default(),
    };
    sample.chapters_view = sample_chapters_view(
        &sample,
        None,
        &[],
        chapter_math::ChapterDetection::default(),
    );
    sample
}

/// Representative Up Next content for the short-queue / single-URL state used by
/// the visual smoke hook (`OKP_OPEN_SIDE_PANEL_ON_STARTUP=up-next-empty`). Fixture
/// data only — the live panel always renders from `Mpv::observed_chapters` and
/// the loaded playlist. It exercises the PRD §2.6 "Empty (single URL / no folder)"
/// state: one now-playing stream URL, no chapters, no bookmarks — the surface
/// that used to render a bare dead "No folder queue" string and now pins the
/// now-playing item plus the "Add files to queue" affordance.
pub(crate) fn side_panel_empty_up_next_sample() -> SidePanelSnapshot {
    let url = "https://stream.example.com/live/channel-one.m3u8".to_owned();
    let mut sample = SidePanelSnapshot {
        has_media: true,
        current_file: None,
        current_url: Some(url.clone()),
        current_title: None,
        playlist: vec![PlaylistItem::Url(url)],
        titled_queue: None,
        queue_current: Some(0),
        queue_next: None,
        chapters: Vec::new(),
        duration: None,
        chapters_view: ChaptersView::default(),
        ab_loop: AbLoopState::default(),
    };
    sample.chapters_view = sample_chapters_view(
        &sample,
        None,
        &[],
        chapter_math::ChapterDetection::default(),
    );
    sample
}

/// Metadata-less local media with a known duration, used by the interval-fallback visual
/// smoke state. A bookmark is included so the three source types remain visibly separate.
pub(crate) fn side_panel_interval_preview_sample() -> SidePanelSnapshot {
    let current_file = PathBuf::from("/media/home-video/Cabin Weekend.mp4");
    let mut sample = SidePanelSnapshot {
        has_media: true,
        current_file: Some(current_file.clone()),
        current_url: None,
        current_title: None,
        playlist: vec![PlaylistItem::Local(current_file)],
        titled_queue: None,
        queue_current: Some(0),
        queue_next: None,
        chapters: Vec::new(),
        duration: Some(3600.0),
        chapters_view: ChaptersView::default(),
        ab_loop: AbLoopState::default(),
    };
    sample.chapters_view = sample_chapters_view(
        &sample,
        None,
        &[742.0],
        chapter_math::ChapterDetection::default(),
    );
    sample
}

/// Freeze the live poll and render the side panel from fixture data so the
/// Chapters and Up Next surfaces can be screenshot-tested without loaded media.
/// The freeze lasts only until real media loads: [`update_up_next_panel`]
/// releases it and rebuilds live rows, so an inherited env var can never pin
/// fixtures over a real session. Presentational smoke hook only; production
/// code never calls this.
pub(crate) fn open_side_panel_preview(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    chrome: &ChromeVisibility,
    mode: SidePanelMode,
    snapshot: SidePanelSnapshot,
) {
    controls.side_panel_preview_frozen.set(true);

    // Like a tab click, the startup choice survives late chapter or duration data.
    controls.side_panel_manual_mode.set(true);
    controls.side_panel_mode.set(mode);
    set_side_panel_user_visible(
        &controls.up_next_revealer,
        &controls.side_panel_fade_revealer,
        &controls.chapters_button,
        &controls.side_panel_user_visible,
        &controls.side_panel_pinned,
        chrome,
        true,
    );

    update_side_panel_tab_state(&controls.chapters_tab, &controls.up_next_tab, mode);

    clear_list_box(&controls.up_next_list);
    let mut actions = Vec::new();
    match mode {
        SidePanelMode::Chapters => {
            render_chapters_panel(controls, state, &snapshot, &mut actions);
            controls
                .side_panel_stack
                .set_visible_child_name(SIDE_PANEL_PAGE_CHAPTERS);
        }
        SidePanelMode::UpNext => render_playlist_panel(controls, &snapshot),
    }
    controls.side_panel_actions.replace(actions);
    let duration = snapshot.duration.unwrap_or(0.0);
    if duration > 0.0 {
        controls.seek.set_range(0.0, duration);
    }
    update_snapshot_timeline_marks(controls, &snapshot, duration);
    // The fixture's media is the detector's item, so Detect chapters resolves on it.
    let source_key = media_identity(
        snapshot.current_file.as_deref(),
        snapshot.current_url.as_deref(),
    );
    controls
        .chapter_detection
        .borrow_mut()
        .observe_source(source_key.as_deref());
    controls.side_panel_snapshot.replace(snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn startup_up_next_survives_late_duration() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder()
                .application(&crate::tests::test_application())
                .build();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let chrome = Rc::new(ChromeVisibility::new());
            let controls = build_controls(
                &window,
                Rc::new(RefCell::new(None)),
                Rc::clone(&state),
                Rc::new(Cell::new(false)),
                Rc::new(Cell::new(false)),
                Rc::new(StatusToast::new()),
                Rc::clone(&chrome),
            );
            for late in [false, true] {
                open_side_panel_preview(
                    &controls,
                    &state,
                    &chrome,
                    SidePanelMode::UpNext,
                    side_panel_preview_sample(),
                );
                state.borrow_mut().current_file = Some("landscape.mkv".into());
                if late {
                    // The path is known before mpv reports the duration.
                    update_up_next_panel(&controls, &state, &chrome);
                }
                let mut live = SidePanelSnapshot {
                    has_media: true,
                    current_file: state.borrow().current_file.clone(),
                    duration: Some(600.0),
                    ..Default::default()
                };
                live.chapters_view = sample_chapters_view(&live, None, &[], Default::default());
                assert!(!live.chapters_view.markers.is_empty());
                apply_side_panel_snapshot(&controls, &state, &chrome, live);
                assert_eq!(
                    controls.side_panel_stack.visible_child_name().as_deref(),
                    Some(SIDE_PANEL_PAGE_UP_NEXT),
                    "late duration: {late}"
                );
            }
            window.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn storyboard_loads_late_rows_after_scrolling_the_chapter_list() {
        crate::tests::on_gtk_thread(|| {
            let entry = serde_json::json!({
                "id": "0123456789a", "duration": 150,
                "chapters": (0..150).map(|t| serde_json::json!({"start_time":t})).collect::<Vec<_>>(),
                "formats": [{
                    "format_id":"sb1","protocol":"mhtml","width":16,"height":8,
                    "rows":1,"columns":10,"fps":1.0,
                    "fragments":(0..15).map(|i| serde_json::json!({
                        "url": format!("https://i.ytimg.com/sb/0123456789a/M{i}.jpg")
                    })).collect::<Vec<_>>()
                }]
            });
            let mut player = PlayerState {
                storyboard: okp_core::youtube_storyboard::Storyboard::from_mpv_hook(
                    "https://youtu.be/0123456789a",
                    &entry.to_string(),
                ),
                ..PlayerState::default()
            };
            let scroller = gtk::ScrolledWindow::new();
            let list = gtk::ListBox::new();
            scroller.set_child(Some(&list));
            let mut actions = vec![SidePanelAction::None];
            list.append(&panel_heading_row("Chapters"));
            let chapter = |index| ChapterRow {
                index,
                time: index as f64,
                title: format!("Chapter {index}"),
                time_label: format!("{index}s"),
                is_current: index == 0,
                thumbnail: None,
            };
            for i in 0..150 {
                list.append(&chapter_row(&chapter(i), None, true));
                actions.push(SidePanelAction::Chapter(i as f64));
            }
            scroller.size_allocate(&gtk::Allocation::new(0, 0, 360, 280), -1);
            let top = visible_chapter_times(&list, &actions).unwrap();
            assert_eq!(top.0, 0.0);
            assert!(top.1 < 10.0);
            let first = request_storyboard_page(&mut player, top).unwrap();
            let adj = scroller.vadjustment();
            adj.set_value(adj.upper() - adj.page_size());
            let bottom = visible_chapter_times(&list, &actions).unwrap();
            assert!(bottom.0 > 128.0);
            assert_eq!(bottom.1, 149.0);
            assert!(request_storyboard_page(&mut player, bottom).is_none());
            drop(first);
            let last = request_storyboard_page(&mut player, bottom).unwrap();
            drop(last);
            assert!(request_storyboard_page(&mut player, bottom).is_none());

            for time in 0..okp_core::youtube_storyboard::MAX_FRAMES {
                retain_chapter_frame(&mut player, time as i64 * 1000, vec![1]);
            }
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 16, 8)
                    .unwrap();
            pixels.fill(0x4488aaff);
            retain_chapter_frame(
                &mut player,
                149000,
                pixels.save_to_bufferv("jpeg", &[]).unwrap(),
            );
            assert_eq!(
                player.storyboard_frames.len(),
                okp_core::youtube_storyboard::MAX_FRAMES
            );
            assert!(!player.storyboard_frames.contains_key(&0));
            let jpeg = lookup_storyboard_frame(&player.storyboard_frames, 149.0).unwrap();
            let row = chapter_row(&chapter(149), Some(jpeg), true);
            // Both measurements must include the list's row style and padding.
            let placeholder = list.row_at_index(150).unwrap();
            let height = placeholder.measure(gtk::Orientation::Vertical, 360).1;
            list.remove(&placeholder);
            list.append(&row);
            scroller.size_allocate(&gtk::Allocation::new(0, 0, 360, 280), -1);
            assert_eq!(visible_chapter_times(&list, &actions), Some(bottom));
            let overlay = row.child().unwrap().first_child().unwrap();
            let picture = overlay
                .first_child()
                .unwrap()
                .next_sibling()
                .unwrap()
                .downcast::<gtk::Picture>()
                .unwrap();
            assert!(picture.paintable().is_some());
            assert_eq!(row.measure(gtk::Orientation::Vertical, 360).1, height);
            player.private_session = true;
            assert!(request_storyboard_page(&mut player, top).is_none());
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn long_chapter_titles_wrap_in_full_beside_thumbnails_of_one_size() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("frame.png");
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 360)
                    .unwrap();
            pixels.fill(0x4488aaff);
            pixels.savev(&path, "png", &[]).unwrap();
            let picture = fs::read(&path).unwrap();
            let long = "An unusually long chapter title for checking text wrapping in the \
                        player with ContinuousUnbrokenWordsAcrossTheView and a little more";
            let row = |index: usize, title: &str| {
                chapter_row(
                    &ChapterRow {
                        index,
                        time: index as f64 * 10.0,
                        title: title.to_owned(),
                        time_label: format!("00:{:02}", index * 10),
                        is_current: index == 0,
                        thumbnail: Some(path.to_string_lossy().into_owned()),
                    },
                    Some(&picture),
                    false,
                )
            };
            for drawer in [316, 340, 520] {
                let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
                let rows = [row(0, "Chapter 01"), row(1, long), row(2, "Chapter 03")];
                for r in &rows {
                    list.append(r);
                }
                let height = list.measure(gtk::Orientation::Vertical, drawer).1;
                list.size_allocate(&gtk::Allocation::new(0, 0, drawer, height), -1);
                let thumbs: Vec<(i32, i32)> = rows
                    .iter()
                    .map(|r| {
                        let mut found = None;
                        let mut stack = vec![r.clone().upcast::<gtk::Widget>()];
                        while let Some(w) = stack.pop() {
                            if w.has_css_class("okp-chapter-thumb") {
                                found = Some((w.width(), w.height()));
                            }
                            let mut c = w.first_child();
                            while let Some(child) = c {
                                c = child.next_sibling();
                                stack.push(child);
                            }
                        }
                        found.expect("thumbnail")
                    })
                    .collect();
                assert!(
                    thumbs
                        .iter()
                        .all(|t| *t == (CHAPTER_THUMB_WIDTH, CHAPTER_THUMB_HEIGHT)),
                    "drawer {drawer}: {thumbs:?}"
                );
                let mut stack = vec![rows[1].clone().upcast::<gtk::Widget>()];
                let mut checked = false;
                while let Some(w) = stack.pop() {
                    if let Ok(label) = w.clone().downcast::<gtk::Label>()
                        && label.text() == long
                    {
                        assert!(
                            !label.layout().is_ellipsized(),
                            "drawer {drawer} cut the title"
                        );
                        checked = true;
                    }
                    let mut c = w.first_child();
                    while let Some(child) = c {
                        c = child.next_sibling();
                        stack.push(child);
                    }
                }
                assert!(checked);
            }
        });
    }

    #[test]
    fn storyboard_frame_lookup_matches_exact_nearby_and_ignores_distant_timestamps() {
        let mut frames = HashMap::new();
        frames.insert(0, vec![1, 2, 3]);
        frames.insert(455_000, vec![4, 5, 6]);

        assert_eq!(
            lookup_storyboard_frame(&frames, 0.0),
            Some([1u8, 2, 3].as_slice())
        );
        assert_eq!(
            lookup_storyboard_frame(&frames, 456.2),
            Some([4u8, 5, 6].as_slice())
        );
        assert_eq!(lookup_storyboard_frame(&frames, 460.0), None);
        assert_eq!(lookup_storyboard_frame(&frames, -1.0), None);
    }

    #[test]
    fn youtube_storyboard_private_session_discards_in_memory_frames_and_cancels_fetch() {
        let reply = serde_json::json!({
            "videoDetails": { "videoId": "0123456789a", "lengthSeconds": "300" },
            "storyboards": {
                "playerStoryboardSpecRenderer": {
                    "spec": "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=abc|160#90#60#5#5#5000#M$M#sig2"
                }
            }
        });
        let chapters = vec![
            okp_core::url_resolver::ResolvedChapter {
                start: 0.0,
                title: Some("Intro".to_owned()),
            },
            okp_core::url_resolver::ResolvedChapter {
                start: 50.0,
                title: Some("Middle".to_owned()),
            },
        ];
        let board = okp_core::youtube_storyboard::Storyboard::from_player_reply(
            "https://www.youtube.com/watch?v=0123456789a",
            &reply,
            Some(300.0),
            &chapters,
        )
        .expect("storyboard should parse from player reply");

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut state = PlayerState {
            storyboard: Some(board),
            storyboard_fetch_started: true,
            storyboard_cancel: Some(Arc::clone(&cancel)),
            ..PlayerState::default()
        };
        state
            .storyboard_frames
            .insert(thumbnails::chapter_time_key(0.0), vec![0xff, 0xd8, 0xff]);
        state
            .storyboard_frames
            .insert(thumbnails::chapter_time_key(50.0), vec![0xff, 0xd8, 0x00]);
        assert!(lookup_storyboard_frame(&state.storyboard_frames, 0.0).is_some());
        assert!(lookup_storyboard_frame(&state.storyboard_frames, 50.0).is_some());

        // Entering Private Session cancels any in-flight worker, clears in-memory frames,
        // and resets fetch state without touching disk.
        set_private_session(&mut state, true);
        assert!(state.private_session);
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
        assert!(state.storyboard_frames.is_empty());
        assert!(!state.storyboard_fetch_started);
        assert!(state.storyboard.is_some());
        assert_eq!(lookup_storyboard_frame(&state.storyboard_frames, 0.0), None);

        // The pictures of a file ask no server.
        let frame = vec![0xff, 0xd8, 0xff];
        state.storyboard_frames.insert(0, frame.clone());
        assert_eq!(chapter_frame(&state, 0.0), None);
        state.current_file = Some(PathBuf::from("/media/film.mkv"));
        assert_eq!(chapter_frame(&state, 0.0), Some(frame.as_slice()));
        state.current_file = None;
        state.storyboard_frames.clear();

        // Leaving Private Session retains the storyboard plan so thumbnails can refetch.
        set_private_session(&mut state, false);
        assert!(!state.private_session);
        assert!(state.storyboard.is_some());
        assert!(!state.storyboard_fetch_started);
    }
}

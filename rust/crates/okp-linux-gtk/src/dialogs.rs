use super::*;

pub(crate) fn file_dialog(title: &str) -> gtk::FileDialog {
    gtk::FileDialog::builder()
        .title(title)
        .accept_label("Open")
        .modal(true)
        .build()
}

pub(crate) fn open_media_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let dialog = file_dialog("Open media");
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    let media_filter = media_file_filter();
    for filter in [
        media_filter.clone(),
        playlist_file_filter(),
        subtitle_file_filter(),
        all_files_filter(),
    ] {
        filters.append(&filter);
    }
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&media_filter));

    dialog.open_multiple(
        Some(parent),
        None::<&gtk::gio::Cancellable>,
        move |result| match native_file_dialog_paths(result) {
            NativeFileDialogResult::Selected(paths) => {
                if !open_selected_local_paths(&state, paths, "Could not open selected media") {
                    status_toast.show("Could not open selected media");
                }
            }
            NativeFileDialogResult::Cancelled => {}
            NativeFileDialogResult::Failed(error) => {
                eprintln!("Open media dialog failed: {error}");
                status_toast.show("Could not open media chooser");
            }
        },
    );
}

pub(crate) fn open_folder_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let dialog = file_dialog("Open folder");

    dialog.select_multiple_folders(
        Some(parent),
        None::<&gtk::gio::Cancellable>,
        move |result| match native_file_dialog_paths(result) {
            NativeFileDialogResult::Selected(paths) => {
                if !open_selected_local_paths(&state, paths, "Folder has no playable media") {
                    status_toast.show("Folder has no playable media");
                }
            }
            NativeFileDialogResult::Cancelled => {}
            NativeFileDialogResult::Failed(error) => {
                eprintln!("Open folder dialog failed: {error}");
                status_toast.show("Could not open folder chooser");
            }
        },
    );
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum NativeFileDialogResult {
    Selected(Vec<PathBuf>),
    Cancelled,
    Failed(String),
}

pub(crate) fn native_file_dialog_paths(
    result: Result<gtk::gio::ListModel, glib::Error>,
) -> NativeFileDialogResult {
    match result {
        Ok(files) => match local_paths_from_list_model(&files) {
            Ok(paths) => NativeFileDialogResult::Selected(paths),
            Err(error) => NativeFileDialogResult::Failed(error.to_owned()),
        },
        Err(error) if native_file_dialog_was_cancelled(&error) => NativeFileDialogResult::Cancelled,
        Err(error) => NativeFileDialogResult::Failed(error.to_string()),
    }
}

pub(crate) fn local_paths_from_list_model(
    files: &gtk::gio::ListModel,
) -> Result<Vec<PathBuf>, &'static str> {
    if files.n_items() == 0 {
        return Err("file dialog returned an empty selection");
    }

    let mut paths = Vec::with_capacity(files.n_items() as usize);
    for index in 0..files.n_items() {
        let file = files
            .item(index)
            .and_then(|object| object.downcast::<gtk::gio::File>().ok())
            .ok_or("file dialog returned an invalid selection item")?;
        let path = file
            .path()
            .ok_or("file dialog selection is not a local filesystem path")?;
        paths.push(path);
    }
    Ok(paths)
}

pub(crate) fn native_file_dialog_was_cancelled(error: &glib::Error) -> bool {
    error.matches(gtk::DialogError::Cancelled)
        || error.matches(gtk::DialogError::Dismissed)
        || error.matches(gtk::gio::IOErrorEnum::Cancelled)
}

#[allow(deprecated)]
pub(crate) fn open_url_dialog(parent: &gtk::ApplicationWindow, state: Rc<RefCell<PlayerState>>) {
    let dialog = gtk::Dialog::builder()
        .title("Open URL")
        .transient_for(parent)
        .modal(true)
        .build();
    window_frame::command(&dialog);
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Open", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_end(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.append(&command_dialog_title("Open URL"));

    let open_url = state.borrow().url_resolver.open_url_state();
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
        && let Ok(json) = serde_json::to_string(&open_url)
    {
        // What the dialog shows, for Xvfb smokes.
        eprintln!("interaction: open-url-state={json}");
    }
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some(&open_url.placeholder));
    entry.set_activates_default(true);
    // Room for a long link, without holding the dialog wider than a 440 px column.
    entry.set_width_chars(28);
    entry.set_max_width_chars(44);
    // Why the address was refused, until the viewer changes it.
    let refusal = gtk::Label::new(None);
    refusal.add_css_class("okp-info-label");
    refusal.add_css_class("okp-clip-export-error");
    refusal.set_xalign(0.0);
    refusal.set_wrap(true);
    refusal.set_max_width_chars(44);
    refusal.set_visible(false);
    let prefetch_state = Rc::clone(&state);
    let changed_refusal = refusal.clone();
    entry.connect_changed(move |entry| {
        changed_refusal.set_visible(false);
        let text = entry.text();
        prefetch_state
            .borrow_mut()
            .url_resolver
            .prefetch(Some(text.as_str()));
    });
    content.append(&entry);
    content.append(&refusal);

    // The session's resolver probes the host for yt-dlp and says what it means up front. This
    // reserves the YouTube slot honestly (PRD §10.2) without any search/browse widget — the
    // surface takes a link, it is not a browser. The hint is a snapshot for guidance only; the
    // submit plan probes again, so installing yt-dlp while the dialog is open takes effect on
    // the next Open without a reopen (the two can only disagree in the user's favor).
    let resolver_available = open_url.yt_dlp_available;
    let youtube_hint = gtk::Label::new(Some(&open_url.yt_dlp_hint));
    youtube_hint.add_css_class("okp-info-label");
    youtube_hint.set_xalign(0.0);
    youtube_hint.set_wrap(true);
    youtube_hint.set_max_width_chars(44);
    if !resolver_available {
        youtube_hint.add_css_class("okp-info-label-muted");
    }
    content.append(&youtube_hint);

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let text = entry.text().trim().to_owned();
            if let Some(notice) = route_open_url_text(&state, text) {
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!("interaction: open-url-notice={notice}");
                }
                refusal.set_text(&notice);
                refusal.set_visible(true);
                entry.grab_focus_without_selecting();
                return;
            }
        } else {
            state.borrow_mut().url_resolver.prefetch(None);
        }
        dialog.close();
    });

    dialog.present();
}

/// What Open URL does with the text the user accepted; returns the notice to show, if any.
///
/// An `ok-player:` link is checked first and runs exactly as if a page had launched it, in turn
/// in the launch queue, so it never reaches the YouTube or engine routing. Anything else goes
/// by the session resolver's plan: a stream URL, or a page URL yt-dlp can resolve, opens at
/// once as the user's own open; a page URL without yt-dlp or text that is no URL gets the
/// plan's notice.
pub(crate) fn route_open_url_text(
    state: &Rc<RefCell<PlayerState>>,
    text: String,
) -> Option<String> {
    if ok_player_uri::is_link(std::ffi::OsStr::new(&text)) {
        dispatch_link_text(state, &text, LinkOrigin::OpenUrl);
        return None;
    }
    let plan = {
        let state = state.borrow();
        let plan = state.url_resolver.plan_open_url(&text);
        if crate::playlist_ops::names_nothing(&state) || !state.settings.replay_cache_enabled() {
            plan
        } else {
            state.replay_cache.open_library_plan(plan)
        }
    };
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
        && let Ok(json) = serde_json::to_string(&plan)
    {
        eprintln!("interaction: open-url-plan={json}");
    }
    match plan {
        OpenUrlPlan::PlayDirect { url } | OpenUrlPlan::PlayResolved { url } => {
            load_media_url(state, url);
            None
        }
        OpenUrlPlan::ToolingMissing { message, .. } | OpenUrlPlan::Invalid { message } => {
            Some(message)
        }
    }
}

#[allow(deprecated)]
pub(crate) fn open_go_to_time_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let Some((position, duration)) = go_to_time_snapshot(&state) else {
        status_toast.show("Open media first");
        return;
    };
    show_go_to_time_dialog(parent, state, status_toast, position, duration);
}

#[allow(deprecated)]
pub(crate) fn show_go_to_time_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    position: f64,
    duration: f64,
) {
    let dialog = gtk::Dialog::builder()
        .title("Go to Time")
        .transient_for(parent)
        .modal(true)
        .build();
    window_frame::command(&dialog);
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Go", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_end(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.append(&command_dialog_title("Go to Time"));

    let label = gtk::Label::new(Some("Enter a timecode or seconds."));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    content.append(&label);

    let entry = gtk::Entry::new();
    entry.add_css_class("okp-sub-adjust-entry");
    gtk::prelude::EntryExt::set_alignment(&entry, 1.0);
    entry.set_input_purpose(gtk::InputPurpose::Number);
    entry.set_text(&time_code::format(position));
    entry.set_placeholder_text(Some("1:23 or 90"));
    entry.set_activates_default(true);
    entry.set_width_chars(18);
    content.append(&entry);

    let range = if duration.is_finite() && duration > 0.0 {
        format!("Duration {}", time_code::format(duration))
    } else {
        "Duration unknown".to_owned()
    };
    let hint = gtk::Label::new(Some(&range));
    hint.add_css_class("okp-info-label");
    hint.set_xalign(0.0);
    content.append(&hint);

    let focus_entry = entry.clone();
    dialog.connect_response(move |dialog, response| {
        if response != gtk::ResponseType::Accept {
            dialog.close();
            return;
        }

        let text = entry.text();
        let Some(mut target) = time_code::parse(Some(text.as_str())) else {
            entry.add_css_class("is-error");
            status_toast.show("Enter a valid timecode");
            return;
        };

        if let Some((_, duration)) = go_to_time_snapshot(&state) {
            if duration.is_finite() && duration > 0.0 {
                target = target.min(duration);
            }
        } else {
            status_toast.show("Open media first");
            dialog.close();
            return;
        }

        if seek_to_time(&state, target) {
            status_toast.show(&nav_readout_for_target(&state, target));
            dialog.close();
        } else {
            status_toast.show("Could not seek");
        }
    });

    dialog.present();
    focus_entry.grab_focus();
    focus_entry.select_region(0, -1);
}

pub(crate) fn go_to_time_snapshot(state: &Rc<RefCell<PlayerState>>) -> Option<(f64, f64)> {
    let state = state.borrow();
    if !has_loaded_media_state(&state) {
        return None;
    }

    let playback = state
        .mpv
        .as_ref()
        .map(|mpv| mpv.observed_playback_state())?;
    let position = playback.time_pos.unwrap_or(0.0).max(0.0);
    let duration = playback.duration.unwrap_or(0.0).max(0.0);
    Some((position, duration))
}

#[allow(deprecated)]
pub(crate) fn open_clear_history_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let dialog = gtk::Dialog::builder()
        .title("Clear watch history?")
        .transient_for(parent)
        .modal(true)
        .build();
    window_frame::command(&dialog);
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Clear", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Cancel);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(14);
    content.set_margin_end(14);
    content.set_margin_bottom(14);
    content.set_margin_start(14);
    content.append(&command_dialog_title("Clear watch history?"));

    let message = gtk::Label::new(Some(
        "This removes all resume positions, Continue Watching entries, bookmarks, your added chapters, what you watched or marked as viewed on the YouTube page, and the list and transcripts of the videos you sent to Scribe. What Scribe has stays there. This can’t be undone.",
    ));
    message.set_xalign(0.0);
    message.set_wrap(true);
    content.append(&message);

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            clear_history(&state, &status_toast);
        }
        dialog.close();
    });

    dialog.present();
}

/// A question before something that cannot be taken back. `answered` gets the response of the
/// button, or another one when the dialog is closed without one; the dialog is gone by then.
#[allow(deprecated)]
pub(crate) fn open_question_dialog(
    parent: Option<&gtk::Window>,
    title: &str,
    message: Option<&str>,
    buttons: &[(&str, gtk::ResponseType)],
    default: gtk::ResponseType,
    answered: impl Fn(gtk::ResponseType) + 'static,
) -> gtk::Window {
    let dialog = gtk::Dialog::builder().title(title).modal(true).build();
    dialog.set_transient_for(parent);
    window_frame::command(&dialog);
    for (label, response) in buttons {
        dialog.add_button(label, *response);
    }
    dialog.set_default_response(default);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(14);
    content.set_margin_end(14);
    content.set_margin_bottom(14);
    content.set_margin_start(14);
    content.append(&command_dialog_title(title));
    if let Some(message) = message {
        let message = gtk::Label::new(Some(message));
        message.set_xalign(0.0);
        message.set_wrap(true);
        content.append(&message);
    }

    dialog.connect_response(move |dialog, response| {
        dialog.destroy();
        answered(response);
    });

    dialog.present();
    dialog.upcast()
}

/// The open dialog with this title, for tests that answer it.
#[cfg(test)]
pub(crate) fn open_question(title: &str) -> Option<gtk::Window> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|window| window.downcast::<gtk::Window>().ok())
        .find(|window| window.is_visible() && window.title().as_deref() == Some(title))
}

/// Press the button with this label, as the viewer does.
#[cfg(test)]
pub(crate) fn press_button(root: &impl IsA<gtk::Widget>, label: &str) {
    let mut widgets = vec![root.as_ref().clone()];
    while let Some(widget) = widgets.pop() {
        if let Some(button) = widget.downcast_ref::<gtk::Button>()
            && button.label().as_deref() == Some(label)
        {
            button.emit_clicked();
            return;
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            widgets.push(next);
        }
    }
    panic!("no button {label:?}");
}

pub(crate) fn command_dialog_title(title: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(title));
    label.add_css_class("okp-command-dialog-title");
    label.set_xalign(0.0);
    label
}

#[allow(deprecated)]
pub(crate) fn open_subtitle_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
) {
    let dialog = gtk::FileChooserDialog::new(
        Some("Add subtitle"),
        Some(parent),
        gtk::FileChooserAction::Open,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Add", gtk::ResponseType::Accept),
        ],
    );
    dialog.set_modal(true);
    window_frame::native_title(&dialog);
    dialog.add_filter(&subtitle_file_filter());
    dialog.add_filter(&all_files_filter());

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept
            && let Some(path) = dialog.file().and_then(|file| file.path())
        {
            load_subtitle_path(&state, path);
        }
        dialog.close();
    });

    dialog.present();
}

#[allow(deprecated)]
pub(crate) fn open_playlist_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let dialog = gtk::FileChooserDialog::new(
        Some("Open playlist"),
        Some(parent),
        gtk::FileChooserAction::Open,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Open", gtk::ResponseType::Accept),
        ],
    );
    dialog.set_modal(true);
    window_frame::native_title(&dialog);
    dialog.add_filter(&playlist_file_filter());
    dialog.add_filter(&all_files_filter());

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept
            && let Some(path) = dialog.file().and_then(|file| file.path())
        {
            load_m3u_playlist(&state, &path, &status_toast);
        }
        dialog.close();
    });

    dialog.present();
}

#[allow(deprecated)]
pub(crate) fn save_playlist_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let dialog = gtk::FileChooserDialog::new(
        Some("Save playlist"),
        Some(parent),
        gtk::FileChooserAction::Save,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Save", gtk::ResponseType::Accept),
        ],
    );
    dialog.set_modal(true);
    window_frame::native_title(&dialog);
    dialog.set_current_name("OK Player Playlist.m3u");
    dialog.add_filter(&playlist_file_filter());
    dialog.add_filter(&all_files_filter());

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept
            && let Some(path) = dialog.file().and_then(|file| file.path())
        {
            save_m3u_playlist(&state, path, &status_toast);
        }
        dialog.close();
    });

    dialog.present();
}

#[allow(deprecated)]
pub(crate) fn open_queue_media_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    mode: QueueInsertMode,
) {
    let (title, accept_label) = match mode {
        QueueInsertMode::Append => ("Add to Queue", "Add"),
        QueueInsertMode::PlayNext => ("Play Next", "Add"),
    };
    let dialog = gtk::FileChooserDialog::new(
        Some(title),
        Some(parent),
        gtk::FileChooserAction::Open,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            (accept_label, gtk::ResponseType::Accept),
        ],
    );
    dialog.set_modal(true);
    window_frame::native_title(&dialog);
    dialog.set_select_multiple(true);
    dialog.add_filter(&media_file_filter());
    dialog.add_filter(&all_files_filter());

    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            queue_media_paths(&state, file_chooser_paths(dialog), mode, &status_toast);
        }
        dialog.close();
    });

    dialog.present();
}

#[allow(deprecated)]
pub(crate) fn file_chooser_paths(dialog: &gtk::FileChooserDialog) -> Vec<PathBuf> {
    let files = dialog.files();
    let mut paths = Vec::new();
    for index in 0..files.n_items() {
        if let Some(path) = files
            .item(index)
            .and_then(|object| object.downcast::<gtk::gio::File>().ok())
            .and_then(|file| file.path())
        {
            paths.push(path);
        }
    }

    if paths.is_empty()
        && let Some(path) = dialog.file().and_then(|file| file.path())
    {
        paths.push(path);
    }

    paths
}

pub(crate) fn playlist_file_filter() -> gtk::FileFilter {
    extension_filter("M3U playlists", &OpenFormats::current().playlist)
}

pub(crate) fn media_file_filter() -> gtk::FileFilter {
    let formats = OpenFormats::current();
    extension_filter("Media files", &[formats.video, formats.audio].concat())
}

pub(crate) fn subtitle_file_filter() -> gtk::FileFilter {
    extension_filter("Subtitle files", &OpenFormats::current().subtitle)
}

fn extension_filter(name: &str, extensions: &[String]) -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(name));
    for pattern in extension_patterns(extensions) {
        filter.add_pattern(&pattern);
    }
    filter
}

/// The patterns of a chooser filter: they are case-sensitive, so each extension of
/// [`OpenFormats`] is there in both cases.
pub(crate) fn extension_patterns(extensions: &[String]) -> Vec<String> {
    extensions
        .iter()
        .flat_map(|extension| {
            [
                format!("*.{extension}"),
                format!("*.{}", extension.to_ascii_uppercase()),
            ]
        })
        .collect()
}

pub(crate) fn all_files_filter() -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("All files"));
    filter.add_pattern("*");
    filter
}

pub(crate) fn connect_drop(
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    empty_surface: EmptySurface,
) {
    let drop_target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    let enter_surface = empty_surface.clone();
    drop_target.connect_enter(move |_, _, _| {
        enter_surface.set_drop_active(true);
        gdk::DragAction::COPY
    });
    let leave_surface = empty_surface.clone();
    drop_target.connect_leave(move |_| {
        leave_surface.set_drop_active(false);
    });
    let drop_surface = empty_surface;
    drop_target.connect_drop(move |_, value, _, _| {
        drop_surface.set_drop_active(false);
        let Ok(files) = value.get::<gdk::FileList>() else {
            return false;
        };

        load_selected_local_paths(&state, dropped_file_list_paths(&files))
    });
    window.add_controller(drop_target);
}

pub(crate) fn dropped_file_list_paths(files: &gdk::FileList) -> Vec<PathBuf> {
    files
        .files()
        .into_iter()
        .filter_map(|file| file.path())
        .collect()
}

/// Open a file chooser selection or a drop. See [`open_selected_local_paths`].
pub(crate) fn load_selected_local_paths(
    state: &Rc<RefCell<PlayerState>>,
    paths: Vec<PathBuf>,
) -> bool {
    open_selected_local_paths(state, paths, "Folder has no playable media")
}

/// Open a file chooser selection or a drop: media in the given order, folders expanded to their
/// media in natural order, an M3U file when nothing else plays, subtitles on top.
///
/// The session decides: [`plan_local`] sorts the selection by name, as for the other shells, and
/// the playlist opens its sources. A selection of media files is settled by name and plays at
/// once. Anything that may be a folder has to be read first, and a folder on a sleeping network
/// mount or with thousands of entries must not freeze the window, so the playlist reads it on a
/// thread of its own (#1031) and [`poll_playlist`] plays it from the shell's poll. Until then the
/// current playback continues; a newer open, a pick from Up Next or a close supersedes the read.
///
/// Returns false when the selection is known to have nothing to play; a read in flight counts
/// as opened, and `nothing_message` is shown if it finds nothing.
pub(crate) fn open_selected_local_paths(
    state: &Rc<RefCell<PlayerState>>,
    paths: Vec<PathBuf>,
    nothing_message: &'static str,
) -> bool {
    let (sources, subtitles) = match plan_local(&paths, Folders::Unread, has_loaded_media(state)) {
        LocalOpenPlan::Open { sources, subtitles } => (sources, subtitles),
        LocalOpenPlan::AddSubtitles { paths } => (Vec::new(), paths),
        LocalOpenPlan::Nothing => (Vec::new(), Vec::new()),
    };
    let sources = sources
        .into_iter()
        .map(PlaylistItem::Local)
        .collect::<Vec<_>>();
    // Without sources too: a selection of subtitles still supersedes a folder being read.
    let opening = state
        .borrow_mut()
        .playlist
        .open(&sources, subtitles.clone());
    match opening {
        Opening::Play(open) => play_planned(state, open),
        Opening::Reading => {
            let mut state = state.borrow_mut();
            crate::playlist_ops::chooses_a_read(&mut state);
            state.open_nothing_message = nothing_message;
            true
        }
        Opening::Nothing => load_selected_subtitles(state, subtitles),
    }
}

/// The synchronous expansion the chooser and drop used before #1031; kept as the oracle the
/// background read is checked against.
#[cfg(test)]
pub(crate) fn load_selected_local_paths_synchronously(
    state: &Rc<RefCell<PlayerState>>,
    paths: Vec<PathBuf>,
) -> bool {
    let media_paths = selected_media_paths(&paths);
    match media_paths.as_slice() {
        [path] => {
            load_media_path(state, path.clone());
            load_selected_subtitles(state, selected_subtitle_paths(&paths));
            return true;
        }
        [] => {}
        _ => {
            let playlist = media_paths
                .into_iter()
                .map(PlaylistItem::Local)
                .collect::<Vec<_>>();
            let loaded = play_list(state, playlist);
            if loaded {
                load_selected_subtitles(state, selected_subtitle_paths(&paths));
            }
            return loaded;
        }
    }

    if let Some(path) = selected_playlist_path(&paths) {
        return load_m3u_playlist_silent(state, &path);
    }

    load_selected_subtitles(state, selected_subtitle_paths(&paths))
}

/// The old synchronous expansion of a selection (test oracle for #1031).
#[cfg(test)]
pub(crate) fn selected_media_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut media_paths = Vec::new();
    for path in paths {
        if path.is_dir() {
            media_paths.extend(media_paths_in_directory(path));
        } else if is_media_path(path) {
            media_paths.push(path.clone());
        }
    }
    unique_media_paths(media_paths)
}

/// The subtitles of a selection as the shell itself picked them (test oracle for #993).
#[cfg(test)]
pub(crate) fn selected_subtitle_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut subtitles = Vec::new();
    for path in paths {
        if is_subtitle_path(path) && !subtitles.iter().any(|existing| existing == path) {
            subtitles.push(path.clone());
        }
    }
    subtitles
}

#[cfg(test)]
pub(crate) fn selected_playlist_path(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|path| is_playlist_path(path)).cloned()
}

pub(crate) fn load_selected_subtitles(
    state: &Rc<RefCell<PlayerState>>,
    paths: Vec<PathBuf>,
) -> bool {
    let mut loaded = false;
    for path in paths {
        loaded |= load_subtitle_path(state, path);
    }
    loaded
}

#[cfg(test)]
#[allow(deprecated)]
mod open_url_dialog_tests {
    use super::*;
    use crate::tests::{descendants_with_class, find_descendant, on_gtk_thread, settle_main_loop};

    fn dialogs_on_screen() -> Vec<gtk::Dialog> {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|window| window.downcast::<gtk::Dialog>().ok())
            .filter(|dialog| dialog.title().as_deref() == Some("Open URL") && dialog.is_visible())
            .collect()
    }

    fn shown_lines(dialog: &gtk::Dialog) -> Vec<String> {
        descendants_with_class(dialog.upcast_ref(), "okp-info-label")
            .into_iter()
            .filter(|label| label.is_visible())
            .filter_map(|label| label.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .collect()
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_refused_address_stays_in_the_dialog_until_it_is_corrected() {
        on_gtk_thread(|| {
            const REFUSED: &str = "Enter a valid stream URL";
            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                history: history::HistoryStore::open_test(root.path().join("history.json")),
                ..PlayerState::default()
            }));
            let parent = gtk::ApplicationWindow::builder().build();
            parent.present();
            open_url_dialog(&parent, Rc::clone(&state));
            settle_main_loop(20);
            let dialog = dialogs_on_screen().pop().expect("the dialog opened");
            let entry = find_descendant::<gtk::Entry>(dialog.upcast_ref()).unwrap();
            assert!(!shown_lines(&dialog).contains(&REFUSED.to_owned()));

            entry.set_text("example.com/film.mkv");
            dialog.response(gtk::ResponseType::Accept);
            settle_main_loop(20);
            assert_eq!(dialogs_on_screen().len(), 1, "the dialog closed");
            assert_eq!(entry.text(), "example.com/film.mkv");
            assert_eq!(entry.selection_bounds(), None, "typing would replace it");
            assert!(
                shown_lines(&dialog).contains(&REFUSED.to_owned()),
                "nothing says why: {:?}",
                shown_lines(&dialog)
            );
            assert_eq!(state.borrow().current_url, None);

            entry.set_text("https://example.com/film.mkv");
            assert!(
                !shown_lines(&dialog).contains(&REFUSED.to_owned()),
                "the old refusal stands beside a new address"
            );
            dialog.response(gtk::ResponseType::Accept);
            settle_main_loop(20);
            assert_eq!(
                state.borrow().current_url.as_deref(),
                Some("https://example.com/film.mkv")
            );
            assert!(dialogs_on_screen().is_empty(), "an accepted address closes");
            parent.destroy();
        });
    }
}

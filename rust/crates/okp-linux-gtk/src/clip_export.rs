//! Export Clip through the session's clip export coordinator (#993).
//!
//! [`SessionClipExport`] owns eligibility, range parsing, the suggested file name,
//! destination checks, the FFmpeg job, its progress, cancellation and the verified
//! result. This shell describes the loaded media, presents the window and the native
//! save picker, and shows what the coordinator reports.

use super::*;

use okp_core::ab_loop::AbLoopPoints;
use okp_core::clip_export::ClipExportFormat;
use okp_core::save_export::SavePickerOutcome;
use okp_session::clip_export::{
    ClipExportActionResult, ClipExportJobState, ClipExportPoll, ClipExportSource, ClipExportView,
    SessionClipExport,
};

/// How often a running export is polled.
const CLIP_EXPORT_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Test-only: skip the save picker and export into this folder under the suggested name.
const DESTINATION_DIR_ENV: &str = "OKP_CLIP_EXPORT_DESTINATION_DIR";

/// The shell's handle on the session's clip export coordinator.
pub(crate) struct ClipExportRuntime {
    export: SessionClipExport,
    poller: Option<glib::SourceId>,
    dialog: Option<Rc<ClipExportDialog>>,
}

impl Default for ClipExportRuntime {
    fn default() -> Self {
        Self {
            // The shell polls the coordinator on its own timer while a job runs.
            export: SessionClipExport::new(Arc::new(|| {})),
            poller: None,
            dialog: None,
        }
    }
}

impl ClipExportRuntime {
    pub(crate) fn view(
        &self,
        source: &ClipExportSource,
        ab_loop: AbLoopPoints,
        start_text: Option<&str>,
        end_text: Option<&str>,
        format: ClipExportFormat,
    ) -> ClipExportView {
        self.export
            .view(source, ab_loop, start_text, end_text, Some(format))
    }

    pub(crate) fn start(
        &mut self,
        source: &ClipExportSource,
        start_seconds: f64,
        end_seconds: f64,
        format: ClipExportFormat,
        destination: &str,
    ) -> ClipExportActionResult {
        self.export
            .start(source, start_seconds, end_seconds, format, destination)
    }

    pub(crate) fn cancel(&mut self) -> ClipExportActionResult {
        self.export.cancel()
    }

    pub(crate) fn dismiss(&mut self) -> ClipExportActionResult {
        self.export.dismiss()
    }

    pub(crate) fn poll(&mut self) -> ClipExportPoll {
        self.export.poll()
    }

    fn job_active(&self) -> bool {
        self.export.job().state.is_active()
    }
}

/// The loaded media as the clip export coordinator sees it.
pub(crate) fn clip_export_source(state: &PlayerState) -> ClipExportSource {
    let playback = state.mpv.as_ref().map(|mpv| mpv.observed_playback_state());
    let has_media = has_loaded_media_state(state);
    ClipExportSource {
        local_path: state.current_file.clone(),
        url: state.current_url.clone(),
        loaded: state.media_load_state == network_media::MediaLoadState::Playing,
        duration: playback.as_ref().and_then(|playback| playback.duration),
        position: playback.as_ref().and_then(|playback| playback.time_pos),
        title: has_media.then(|| current_media_title(state)),
        network: None,
    }
}

fn clip_export_ab_loop(state: &PlayerState) -> AbLoopPoints {
    AbLoopPoints {
        a: state.ab_loop.a,
        b: state.ab_loop.b,
    }
}

fn debug_interactions() -> bool {
    env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
}

/// The Export Clip window: start and end, format, progress and the job's outcome.
pub(crate) struct ClipExportDialog {
    window: gtk::Window,
    subtitle: gtk::Label,
    start: gtk::Entry,
    end: gtk::Entry,
    use_ab_loop: gtk::Button,
    video_format: gtk::ToggleButton,
    gif_format: gtk::ToggleButton,
    hint: gtk::Label,
    progress_box: gtk::Box,
    progress_label: gtk::Label,
    progress: gtk::ProgressBar,
    banner: gtk::Box,
    banner_title: gtk::Label,
    banner_detail: gtk::Label,
    reveal: gtk::Button,
    close: gtk::Button,
    cancel_export: gtk::Button,
    export: gtk::Button,
    view: RefCell<Option<ClipExportView>>,
    /// Why the last Start was refused, until the user changes something.
    start_error: RefCell<Option<String>>,
    /// The view last printed for `OKP_DEBUG_INTERACTIONS`.
    reported_view: RefCell<Option<String>>,
    /// Set while the shell fills the fields, so it does not count as user input.
    filling: Cell<bool>,
}

impl ClipExportDialog {
    fn format(&self) -> ClipExportFormat {
        if self.gif_format.is_active() {
            ClipExportFormat::AnimatedGif
        } else {
            ClipExportFormat::VideoClip
        }
    }

    fn fill_range(&self, view: &ClipExportView) {
        self.filling.set(true);
        self.start.set_text(&view.default_start_label);
        self.end.set_text(&view.default_end_label);
        self.filling.set(false);
    }

    fn apply(&self, view: ClipExportView) {
        if debug_interactions()
            && let Ok(json) = serde_json::to_string(&view)
            && self.reported_view.borrow().as_deref() != Some(json.as_str())
        {
            eprintln!("interaction: clip-export-view={json}");
            *self.reported_view.borrow_mut() = Some(json);
        }

        let eligible = view.source_eligible;
        let active = view.job.state.is_active();
        let title = view.source_title.as_deref().unwrap_or("No media");
        self.subtitle.set_text(&match view.source_duration {
            Some(duration) => format!("{title} · {}", time_code::format_clock(duration)),
            None => title.to_owned(),
        });

        let controls = eligible && !active;
        self.start.set_sensitive(controls);
        self.end.set_sensitive(controls);
        self.video_format.set_sensitive(controls);
        self.gif_format.set_sensitive(controls);
        self.use_ab_loop
            .set_visible(eligible && view.ab_loop_start.is_some() && view.ab_loop_end.is_some());
        self.use_ab_loop.set_sensitive(controls);

        match (&view.requested_duration_label, eligible) {
            (Some(duration), true) => {
                self.hint.set_text(&format!(
                    "Clip duration: {duration} · {}",
                    view.suggested_filename
                ));
                self.hint.remove_css_class("okp-clip-export-error");
            }
            (None, true) => {
                self.hint.set_text(&view.range_reason);
                self.hint.add_css_class("okp-clip-export-error");
            }
            (_, false) => self.hint.set_text(""),
        }
        self.hint.set_visible(eligible);

        self.progress_box.set_visible(active);
        if active {
            self.progress_label.set_text(&view.job.status_label);
            match view.job.progress_fraction {
                Some(fraction) => self.progress.set_fraction(fraction.clamp(0.0, 1.0)),
                None => self.progress.pulse(),
            }
        }

        self.reveal.set_visible(false);
        let banner = if !eligible {
            view.source_reason.as_ref().map(|reason| {
                (
                    "danger",
                    "Clip export unavailable".to_owned(),
                    reason.clone(),
                )
            })
        } else if let Some(error) = self.start_error.borrow().clone() {
            Some(("danger", "Could not start export".to_owned(), error))
        } else {
            match view.job.state {
                ClipExportJobState::Idle
                | ClipExportJobState::Running
                | ClipExportJobState::Cancelling => None,
                ClipExportJobState::Completed => {
                    self.reveal.set_visible(view.job.destination.is_some());
                    Some((
                        "accent",
                        view.job.status_label.clone(),
                        view.job.detail_message.clone().unwrap_or_default(),
                    ))
                }
                ClipExportJobState::Cancelled => Some((
                    "warning",
                    view.job.status_label.clone(),
                    view.job.detail_message.clone().unwrap_or_default(),
                )),
                ClipExportJobState::Failed => Some((
                    "danger",
                    view.job.status_label.clone(),
                    view.job
                        .detail_message
                        .clone()
                        .unwrap_or_else(|| "Export failed.".to_owned()),
                )),
            }
        };
        for kind in ["danger", "warning", "accent"] {
            self.banner
                .remove_css_class(&format!("okp-clip-export-banner-{kind}"));
        }
        match banner {
            Some((kind, title, detail)) => {
                self.banner
                    .add_css_class(&format!("okp-clip-export-banner-{kind}"));
                self.banner_title.set_text(&title);
                self.banner_detail.set_text(&detail);
                self.banner_detail.set_visible(!detail.is_empty());
                self.banner.set_visible(true);
            }
            None => self.banner.set_visible(false),
        }

        self.cancel_export.set_visible(active);
        self.cancel_export.set_sensitive(view.job.can_cancel);
        self.export.set_visible(!active);
        self.export.set_sensitive(view.range_ready && !active);
        self.close.set_sensitive(!active);

        *self.view.borrow_mut() = Some(view);
    }
}

fn dialog_of(state: &Rc<RefCell<PlayerState>>) -> Option<Rc<ClipExportDialog>> {
    state.borrow().clip_export.dialog.clone()
}

fn query_view(state: &Rc<RefCell<PlayerState>>, dialog: &ClipExportDialog) -> ClipExportView {
    let start = dialog.start.text();
    let end = dialog.end.text();
    let state = state.borrow();
    state.clip_export.view(
        &clip_export_source(&state),
        clip_export_ab_loop(&state),
        Some(start.as_str()),
        Some(end.as_str()),
        dialog.format(),
    )
}

fn default_view(state: &Rc<RefCell<PlayerState>>, format: ClipExportFormat) -> ClipExportView {
    let state = state.borrow();
    state.clip_export.view(
        &clip_export_source(&state),
        clip_export_ab_loop(&state),
        None,
        None,
        format,
    )
}

fn refresh_dialog(state: &Rc<RefCell<PlayerState>>) {
    if let Some(dialog) = dialog_of(state) {
        let view = query_view(state, &dialog);
        dialog.apply(view);
    }
}

/// Open Export Clip for the loaded media (the More menu's "Export clip/GIF..." row).
pub(crate) fn open_clip_export_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    if let Some(dialog) = dialog_of(&state) {
        dialog.window.present();
        return;
    }

    let window = gtk::Window::builder()
        .title("Export Clip")
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .build();
    window_frame::command(&window);
    window.add_css_class("okp-clip-export-dialog");

    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(12);
    content.set_margin_end(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_width_request(420);
    window.set_child(Some(&content));

    content.append(&command_dialog_title("Export Clip"));
    let subtitle = gtk::Label::new(None);
    subtitle.add_css_class("okp-info-label");
    subtitle.set_xalign(0.0);
    subtitle.set_ellipsize(pango::EllipsizeMode::Middle);
    content.append(&subtitle);

    let range = gtk::Grid::new();
    range.set_column_spacing(8);
    range.set_row_spacing(4);
    let start_heading = gtk::Label::new(Some("Start"));
    start_heading.add_css_class("okp-info-label");
    start_heading.set_xalign(0.0);
    let end_heading = gtk::Label::new(Some("End"));
    end_heading.add_css_class("okp-info-label");
    end_heading.set_xalign(0.0);
    let start = gtk::Entry::new();
    start.set_placeholder_text(Some("00:00"));
    start.set_width_chars(10);
    start.set_activates_default(true);
    start.update_property(&[gtk::accessible::Property::Label("Clip start time")]);
    let end = gtk::Entry::new();
    end.set_placeholder_text(Some("00:10"));
    end.set_width_chars(10);
    end.set_activates_default(true);
    end.update_property(&[gtk::accessible::Property::Label("Clip end time")]);
    let use_ab_loop = gtk::Button::with_label("Use A–B Loop");
    use_ab_loop.set_valign(gtk::Align::End);
    range.attach(&start_heading, 0, 0, 1, 1);
    range.attach(&end_heading, 1, 0, 1, 1);
    range.attach(&start, 0, 1, 1, 1);
    range.attach(&end, 1, 1, 1, 1);
    range.attach(&use_ab_loop, 2, 1, 1, 1);
    content.append(&range);

    let format_heading = gtk::Label::new(Some("Format"));
    format_heading.add_css_class("okp-info-label");
    format_heading.set_xalign(0.0);
    content.append(&format_heading);
    let format_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    format_row.add_css_class("linked");
    format_row.update_property(&[gtk::accessible::Property::Label("Export format")]);
    let video_format = gtk::ToggleButton::with_label("Video Clip (MP4)");
    let gif_format = gtk::ToggleButton::with_label("Animated GIF");
    gif_format.set_group(Some(&video_format));
    video_format.set_active(true);
    format_row.append(&video_format);
    format_row.append(&gif_format);
    content.append(&format_row);

    let hint = gtk::Label::new(None);
    hint.add_css_class("okp-info-label");
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.set_max_width_chars(52);
    content.append(&hint);

    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let progress_label = gtk::Label::new(None);
    progress_label.add_css_class("okp-info-label");
    progress_label.set_xalign(0.0);
    let progress = gtk::ProgressBar::new();
    progress_box.append(&progress_label);
    progress_box.append(&progress);
    progress_box.set_visible(false);
    content.append(&progress_box);

    let banner = gtk::Box::new(gtk::Orientation::Vertical, 2);
    banner.add_css_class("okp-clip-export-banner");
    let banner_title = gtk::Label::new(None);
    banner_title.add_css_class("okp-clip-export-banner-title");
    banner_title.set_xalign(0.0);
    banner_title.set_wrap(true);
    let banner_detail = gtk::Label::new(None);
    banner_detail.add_css_class("okp-info-label");
    banner_detail.set_xalign(0.0);
    banner_detail.set_wrap(true);
    banner_detail.set_max_width_chars(52);
    let reveal = gtk::Button::with_label("Show in Folder");
    reveal.set_halign(gtk::Align::Start);
    banner.append(&banner_title);
    banner.append(&banner_detail);
    banner.append(&reveal);
    banner.set_visible(false);
    content.append(&banner);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.set_margin_top(4);
    let close = gtk::Button::with_label("Close");
    let cancel_export = gtk::Button::with_label("Cancel Export");
    let export = gtk::Button::with_label("Export…");
    export.add_css_class("suggested-action");
    buttons.append(&close);
    buttons.append(&cancel_export);
    buttons.append(&export);
    content.append(&buttons);
    window.set_default_widget(Some(&export));

    let dialog = Rc::new(ClipExportDialog {
        window: window.clone(),
        subtitle,
        start,
        end,
        use_ab_loop,
        video_format,
        gif_format,
        hint,
        progress_box,
        progress_label,
        progress,
        banner,
        banner_title,
        banner_detail,
        reveal,
        close,
        cancel_export,
        export,
        view: RefCell::new(None),
        start_error: RefCell::new(None),
        reported_view: RefCell::new(None),
        filling: Cell::new(false),
    });
    state.borrow_mut().clip_export.dialog = Some(Rc::clone(&dialog));

    let initial = default_view(&state, ClipExportFormat::VideoClip);
    dialog.fill_range(&initial);
    dialog.apply(initial);
    refresh_dialog(&state);

    for entry in [&dialog.start, &dialog.end] {
        let changed_state = Rc::clone(&state);
        let changed_dialog = Rc::downgrade(&dialog);
        entry.connect_changed(move |_| {
            let Some(dialog) = changed_dialog.upgrade() else {
                return;
            };
            if !dialog.filling.get() {
                dialog.start_error.borrow_mut().take();
                refresh_dialog(&changed_state);
            }
        });
    }

    let format_state = Rc::clone(&state);
    let format_dialog = Rc::downgrade(&dialog);
    dialog.video_format.connect_toggled(move |_| {
        if let Some(dialog) = format_dialog.upgrade() {
            dialog.start_error.borrow_mut().take();
            refresh_dialog(&format_state);
        }
    });

    let ab_state = Rc::clone(&state);
    let ab_dialog = Rc::downgrade(&dialog);
    dialog.use_ab_loop.connect_clicked(move |_| {
        let Some(dialog) = ab_dialog.upgrade() else {
            return;
        };
        let view = default_view(&ab_state, dialog.format());
        dialog.start_error.borrow_mut().take();
        dialog.fill_range(&view);
        refresh_dialog(&ab_state);
    });

    let export_state = Rc::clone(&state);
    let export_toast = Rc::clone(&status_toast);
    let export_dialog = Rc::downgrade(&dialog);
    dialog.export.connect_clicked(move |_| {
        if let Some(dialog) = export_dialog.upgrade() {
            begin_export(&export_state, &export_toast, &dialog);
        }
    });

    let cancel_state = Rc::clone(&state);
    dialog.cancel_export.connect_clicked(move |_| {
        cancel_clip_export(&cancel_state);
    });

    let reveal_toast = Rc::clone(&status_toast);
    let reveal_dialog = Rc::downgrade(&dialog);
    dialog.reveal.connect_clicked(move |_| {
        let destination = reveal_dialog.upgrade().and_then(|dialog| {
            dialog
                .view
                .borrow()
                .as_ref()
                .and_then(|view| view.job.destination.clone())
        });
        if let Some(path) = destination {
            reveal_toast.request_file_reveal(PathBuf::from(path));
        }
    });

    let close_state = Rc::clone(&state);
    dialog.close.connect_clicked(move |_| {
        close_clip_export_dialog(&close_state);
    });

    let request_state = Rc::clone(&state);
    window.connect_close_request(move |_| {
        close_clip_export_dialog(&request_state);
        glib::Propagation::Stop
    });

    let keys = gtk::EventControllerKey::new();
    let key_state = Rc::clone(&state);
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            close_clip_export_dialog(&key_state);
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(keys);

    // A job that is still running from an earlier window keeps reporting here.
    if state.borrow().clip_export.job_active() {
        ensure_clip_export_poller(&state, &status_toast);
    }

    if debug_interactions() {
        eprintln!("interaction: clip-export-dialog=open");
    }
    window.present();
    dialog.start.grab_focus();
    dialog.start.select_region(0, -1);
}

/// Close the window: a running export is canceled first and the window stays until it
/// stops; a finished, canceled or failed job is dismissed.
pub(crate) fn close_clip_export_dialog(state: &Rc<RefCell<PlayerState>>) {
    let Some(dialog) = dialog_of(state) else {
        return;
    };
    let job = query_view(state, &dialog).job;
    if job.state.is_active() {
        cancel_clip_export(state);
        return;
    }
    if job.state != ClipExportJobState::Idle {
        let result = state.borrow_mut().clip_export.dismiss();
        report_action("dismiss", &result);
    }
    state.borrow_mut().clip_export.dialog = None;
    if debug_interactions() {
        eprintln!("interaction: clip-export-dialog=closed");
    }
    dialog.window.destroy();
}

fn cancel_clip_export(state: &Rc<RefCell<PlayerState>>) {
    let result = state.borrow_mut().clip_export.cancel();
    report_action("cancel", &result);
    refresh_dialog(state);
}

fn report_action(action: &str, result: &ClipExportActionResult) {
    if debug_interactions()
        && let Ok(json) = serde_json::to_string(result)
    {
        eprintln!("interaction: clip-export-action={action} result={json}");
    }
}

/// Export…: ask where to save (the native save picker, named after the session's
/// suggestion), then start the job.
fn begin_export(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    dialog: &Rc<ClipExportDialog>,
) {
    dialog.start_error.borrow_mut().take();
    let view = query_view(state, dialog);
    dialog.apply(view.clone());
    let (true, Some(start_seconds), Some(end_seconds)) = (
        view.range_ready,
        view.evaluated_start_seconds,
        view.evaluated_end_seconds,
    ) else {
        return;
    };
    let format = dialog.format();
    let start = {
        let state = Rc::clone(state);
        let status_toast = Rc::clone(status_toast);
        move |destination: PathBuf| {
            start_clip_export(
                &state,
                &status_toast,
                start_seconds,
                end_seconds,
                format,
                &destination,
            );
        }
    };

    if let Some(dir) = env::var_os(DESTINATION_DIR_ENV) {
        start(PathBuf::from(dir).join(&view.suggested_filename));
        return;
    }

    let extension = match format {
        ClipExportFormat::VideoClip => "mp4",
        ClipExportFormat::AnimatedGif => "gif",
    };
    let picker = gtk::FileDialog::builder()
        .title("Export Clip")
        .accept_label("Export")
        .initial_name(view.suggested_filename.as_str())
        .modal(true)
        .build();
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(match format {
        ClipExportFormat::VideoClip => "MP4 video",
        ClipExportFormat::AnimatedGif => "Animated GIF",
    }));
    filter.add_pattern(&format!("*.{extension}"));
    filters.append(&filter);
    picker.set_filters(Some(&filters));
    picker.set_default_filter(Some(&filter));
    let picker_dialog = Rc::downgrade(dialog);
    picker.save(
        Some(&dialog.window),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            if picker_dialog.upgrade().is_none() {
                return;
            }
            match native_save_dialog_outcome(result) {
                SavePickerOutcome::Selected(path) => start(path),
                SavePickerOutcome::Cancelled => {}
                SavePickerOutcome::Failed(message) => {
                    eprintln!("Export Clip save picker failed: {message}");
                }
            }
        },
    );
}

fn start_clip_export(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    start_seconds: f64,
    end_seconds: f64,
    format: ClipExportFormat,
    destination: &Path,
) {
    let result = {
        let mut state = state.borrow_mut();
        let source = clip_export_source(&state);
        state.clip_export.start(
            &source,
            start_seconds,
            end_seconds,
            format,
            &destination.to_string_lossy(),
        )
    };
    report_action("start", &result);
    if let Some(dialog) = dialog_of(state) {
        if let ClipExportActionResult::Rejected { reason } = &result {
            *dialog.start_error.borrow_mut() = Some(reason.clone());
        }
        let view = query_view(state, &dialog);
        dialog.apply(view);
    }
    if matches!(result, ClipExportActionResult::Started { .. }) {
        ensure_clip_export_poller(state, status_toast);
    }
}

/// Poll the coordinator until the job stops: progress and the outcome reach the
/// window, and its notices become toasts.
fn ensure_clip_export_poller(state: &Rc<RefCell<PlayerState>>, status_toast: &Rc<StatusToast>) {
    if state.borrow().clip_export.poller.is_some() {
        return;
    }
    let poll_state = Rc::clone(state);
    let poll_toast = Rc::clone(status_toast);
    let source = glib::timeout_add_local(CLIP_EXPORT_POLL_INTERVAL, move || {
        let (outcome, active) = {
            let mut state = poll_state.borrow_mut();
            let outcome = state.clip_export.poll();
            (outcome, state.clip_export.job_active())
        };
        for notice in &outcome.notices {
            if debug_interactions() {
                eprintln!("interaction: clip-export-notice={notice}");
            }
            poll_toast.show(notice);
        }
        if outcome.changed {
            refresh_dialog(&poll_state);
        }
        if active {
            glib::ControlFlow::Continue
        } else {
            poll_state.borrow_mut().clip_export.poller = None;
            glib::ControlFlow::Break
        }
    });
    state.borrow_mut().clip_export.poller = Some(source);
}

/// Test-only: open Export Clip once the media given at launch has loaded, as the
/// More menu row would.
pub(crate) fn open_clip_export_after_load_for_tests(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    if env::var_os("OKP_OPEN_CLIP_EXPORT_AFTER_LOAD").is_none() {
        return;
    }
    let parent = parent.clone();
    let state = Rc::clone(state);
    let status_toast = Rc::clone(status_toast);
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let ready = {
            let state = state.borrow();
            let source = clip_export_source(&state);
            source.loaded && source.duration.is_some_and(|duration| duration > 0.0)
        };
        if ready {
            open_clip_export_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_export_source_describes_local_online_and_empty_players() {
        let mut state = PlayerState::default();
        let empty = clip_export_source(&state);
        assert_eq!(empty, ClipExportSource::default());

        state.current_file = Some(PathBuf::from("/media/Demo Clip.mkv"));
        state.media_load_state = network_media::MediaLoadState::Playing;
        let local = clip_export_source(&state);
        assert_eq!(
            local.local_path,
            Some(PathBuf::from("/media/Demo Clip.mkv"))
        );
        assert_eq!(local.url, None);
        assert!(local.loaded);
        assert!(local.title.is_some());

        state.current_file = None;
        state.current_url = Some("https://example.test/v.mp4".to_owned());
        state.media_load_state = network_media::MediaLoadState::Loading;
        let online = clip_export_source(&state);
        assert_eq!(online.local_path, None);
        assert_eq!(online.url.as_deref(), Some("https://example.test/v.mp4"));
        assert!(!online.loaded);
    }

    #[test]
    fn the_session_decides_what_the_shell_may_export() {
        let mut runtime = ClipExportRuntime::default();
        // Any executable file stands in for FFmpeg; nothing is encoded here.
        assert_eq!(
            runtime.export.configure(
                okp_core::clip_export::ClipExporterMode::Executable,
                Some("/bin/sh".to_owned()),
            ),
            ClipExportActionResult::Configured {}
        );
        // A direct media URL is read over HTTP(S); a site page needs a
        // replay copy this shell does not describe, and says so.
        let direct = ClipExportSource {
            url: Some("https://example.test/v.mp4".to_owned()),
            loaded: true,
            duration: Some(30.0),
            ..ClipExportSource::default()
        };
        let view = runtime.view(
            &direct,
            AbLoopPoints::default(),
            Some("00:02"),
            Some("00:05"),
            ClipExportFormat::VideoClip,
        );
        assert!(view.source_eligible, "{:?}", view.source_reason);
        assert!(view.range_ready);
        let page = ClipExportSource {
            url: Some("https://example.test/watch?v=demo".to_owned()),
            ..direct
        };
        let view = runtime.view(
            &page,
            AbLoopPoints::default(),
            Some("00:02"),
            Some("00:05"),
            ClipExportFormat::VideoClip,
        );
        assert!(!view.source_eligible);
        assert!(!view.range_ready);
        assert_eq!(
            view.source_reason.as_deref(),
            Some(okp_core::clip_export::NetworkClipBlock::ReplayCopyUnavailable.reason())
        );

        let local = ClipExportSource {
            local_path: Some(PathBuf::from("/media/Demo Clip.mkv")),
            loaded: true,
            duration: Some(30.0),
            position: Some(4.0),
            title: Some("Demo Clip.mkv".to_owned()),
            ..ClipExportSource::default()
        };
        let looped = runtime.view(
            &local,
            AbLoopPoints {
                a: Some(2.0),
                b: Some(5.0),
            },
            None,
            None,
            ClipExportFormat::AnimatedGif,
        );
        assert_eq!(looped.default_start, Some(2.0));
        assert_eq!(looped.default_end, Some(5.0));
        assert_eq!(looped.default_start_label, "00:02");
        assert!(looped.source_eligible);
        assert!(looped.range_ready);
        assert_eq!(looped.source_title.as_deref(), Some("Demo Clip"));
        assert_eq!(looped.suggested_filename, "Demo Clip 00-02 to 00-05.gif");
    }
}

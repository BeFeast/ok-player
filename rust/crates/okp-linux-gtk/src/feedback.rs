mod gallery;
mod video;
use super::*;
use okp_core::feedback::{
    Diagnostics, Kind, Metadata, Outbox, Playback, Progress, Report, SendFailure, Stage,
};
use std::collections::HashMap;

const CHANGED: &str = "Feedback status changed. Refresh before answering.";

#[derive(Debug, PartialEq, Eq)]
enum RequestOutcome {
    Ignored,
    Updated(Progress),
    Error(&'static str),
}

struct MyFeedbackState {
    items: Vec<Progress>,
    in_flight: HashMap<u64, u64>,
    next_op: u64,
    closed: bool,
}

impl MyFeedbackState {
    fn new(items: Vec<Progress>) -> Self {
        Self {
            items,
            in_flight: HashMap::new(),
            next_op: 1,
            closed: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn is_busy(&self, issue: u64) -> bool {
        self.in_flight.contains_key(&issue)
    }

    fn begin_request(&mut self, issue: u64) -> Option<u64> {
        if self.closed
            || self.in_flight.contains_key(&issue)
            || !self.items.iter().any(|item| item.issue_number == issue)
        {
            return None;
        }
        let op_id = self.next_op;
        self.next_op = self.next_op.wrapping_add(1).max(1);
        self.in_flight.insert(issue, op_id);
        Some(op_id)
    }

    fn finish_request(
        &mut self,
        issue: u64,
        op_id: u64,
        result: Result<Progress, &'static str>,
    ) -> RequestOutcome {
        if self.closed || self.in_flight.get(&issue) != Some(&op_id) {
            return RequestOutcome::Ignored;
        }
        self.in_flight.remove(&issue);
        let Some(current) = self
            .items
            .iter_mut()
            .find(|item| item.issue_number == issue)
        else {
            return RequestOutcome::Ignored;
        };
        match result {
            Ok(updated) => {
                if updated.revision < current.revision
                    || (updated.revision == current.revision && updated != *current)
                {
                    RequestOutcome::Error(CHANGED)
                } else {
                    *current = updated.clone();
                    RequestOutcome::Updated(updated)
                }
            }
            Err(message) => RequestOutcome::Error(message),
        }
    }

    fn forget(&mut self, issue: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.issue_number != issue);
        self.in_flight.remove(&issue);
        self.items.len() != before
    }

    fn sync_from_form(&mut self, history: Vec<Progress>) {
        if self.closed {
            return;
        }
        self.items = history;
        self.in_flight
            .retain(|issue, _| self.items.iter().any(|item| item.issue_number == *issue));
    }

    fn mark_closed(&mut self) {
        self.closed = true;
        self.in_flight.clear();
    }
}

fn format_progress(item: &Progress) -> String {
    match item.state {
        Stage::Received => format!("#{} · Received", item.issue_number),
        Stage::InProgress => format!("#{} · In progress", item.issue_number),
        Stage::Available => match item.version.as_deref() {
            Some(version) => format!("#{} · Available in {version}", item.issue_number),
            None => format!("#{} · Available", item.issue_number),
        },
        Stage::Verified => match item.version.as_deref() {
            Some(version) => format!("#{} · Verified in {version}", item.issue_number),
            None => format!("#{} · Verified", item.issue_number),
        },
        Stage::Returned => match item.version.as_deref() {
            Some(version) => format!("#{} · Returned for {version}", item.issue_number),
            None => format!("#{} · Returned", item.issue_number),
        },
    }
}

#[derive(Clone)]
struct MyFeedbackSection {
    root: gtk::Box,
    list: gtk::Box,
    outbox: Arc<Outbox>,
    status: gtk::Label,
    state: Rc<RefCell<MyFeedbackState>>,
}

impl MyFeedbackSection {
    fn new(outbox: Arc<Outbox>, initial: Vec<Progress>, status: gtk::Label) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        let heading = label("My Feedback");
        heading.add_css_class("heading");
        let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let scroll = gtk::ScrolledWindow::builder()
            .max_content_height(150)
            .propagate_natural_height(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build();
        root.append(&separator);
        root.append(&heading);
        root.append(&scroll);

        let section = Self {
            root,
            list,
            outbox,
            status,
            state: Rc::new(RefCell::new(MyFeedbackState::new(initial))),
        };
        section.rebuild();
        section
    }

    fn reload_from(&self, history: Vec<Progress>) {
        self.state.borrow_mut().sync_from_form(history);
        self.rebuild();
    }

    fn mark_closed(&self) {
        self.state.borrow_mut().mark_closed();
    }

    fn rebuild(&self) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let snapshot: Vec<(Progress, bool)> = {
            let state = self.state.borrow();
            self.root.set_visible(!state.is_empty());
            state
                .items
                .iter()
                .map(|item| (item.clone(), state.is_busy(item.issue_number)))
                .collect()
        };
        for (item, is_busy) in snapshot {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let summary = label(&format_progress(&item));
            summary.set_hexpand(true);
            row.append(&summary);

            let issue = item.issue_number;
            let refresh_btn = gtk::Button::with_label("Refresh");
            refresh_btn.set_sensitive(!is_busy);
            {
                let section = self.clone();
                refresh_btn.connect_clicked(move |_| {
                    section.start_refresh(issue);
                });
            }
            row.append(&refresh_btn);

            if item.state == Stage::Available {
                let yes_btn = gtk::Button::with_label("Yes, fixed");
                yes_btn.set_sensitive(!is_busy);
                {
                    let section = self.clone();
                    let shown = item.clone();
                    yes_btn.connect_clicked(move |_| {
                        section.start_answer(shown.clone(), true);
                    });
                }
                row.append(&yes_btn);

                let no_btn = gtk::Button::with_label("Still broken");
                no_btn.set_sensitive(!is_busy);
                {
                    let section = self.clone();
                    let shown = item.clone();
                    no_btn.connect_clicked(move |_| {
                        section.start_answer(shown.clone(), false);
                    });
                }
                row.append(&no_btn);
            }

            let remove_btn = gtk::Button::with_label("Remove");
            {
                let section = self.clone();
                remove_btn.connect_clicked(move |_| {
                    section.forget(issue);
                });
            }
            row.append(&remove_btn);
            self.list.append(&row);
        }
    }

    fn start_refresh(&self, issue: u64) {
        let Some(op_id) = self.state.borrow_mut().begin_request(issue) else {
            return;
        };
        self.status.set_text(&format!("Refreshing #{issue}…"));
        self.rebuild();
        let outbox = self.outbox.clone();
        let section = self.clone();
        glib::spawn_future_local(async move {
            let result = gtk::gio::spawn_blocking(move || outbox.refresh_progress(issue))
                .await
                .unwrap_or(Err(
                    "Feedback status is unavailable. Refresh before answering.",
                ));
            let outcome = section
                .state
                .borrow_mut()
                .finish_request(issue, op_id, result);
            match outcome {
                RequestOutcome::Ignored => {}
                RequestOutcome::Updated(updated) => {
                    section
                        .status
                        .set_text(&format!("Updated: {}", format_progress(&updated)));
                    section.rebuild();
                    mark_seen(section.outbox.clone(), vec![updated]);
                }
                RequestOutcome::Error(message) => {
                    section.status.set_text(message);
                    section.rebuild();
                }
            }
        });
    }

    fn start_answer(&self, shown: Progress, fixed: bool) {
        let issue = shown.issue_number;
        let Some(op_id) = self.state.borrow_mut().begin_request(issue) else {
            return;
        };
        self.status
            .set_text(&format!("Sending response for #{issue}…"));
        self.rebuild();
        let outbox = self.outbox.clone();
        let section = self.clone();
        glib::spawn_future_local(async move {
            let result = gtk::gio::spawn_blocking(move || outbox.answer(&shown, fixed))
                .await
                .unwrap_or(Err(
                    "Feedback status is unavailable. Refresh before answering.",
                ));
            let outcome = section
                .state
                .borrow_mut()
                .finish_request(issue, op_id, result);
            match outcome {
                RequestOutcome::Ignored => {}
                RequestOutcome::Updated(updated) => {
                    section
                        .status
                        .set_text(&format!("Updated: {}", format_progress(&updated)));
                    section.rebuild();
                }
                RequestOutcome::Error(message) => {
                    section.status.set_text(message);
                    section.rebuild();
                }
            }
        });
    }

    fn forget(&self, issue: u64) {
        match self.outbox.forget_receipt(issue) {
            Ok(()) => {
                if self.state.borrow_mut().forget(issue) {
                    self.status
                        .set_text(&format!("Removed #{issue} from this device."));
                    self.rebuild();
                }
            }
            Err(message) => self.status.set_text(message),
        }
    }
}

pub(super) fn report_metadata(
    saved: Option<&Metadata>,
    updates: Option<&signed_appimage::AppImageUpdates>,
) -> Metadata {
    if let Some(meta) = saved {
        return meta.clone();
    }
    let (source, channel) = match updates {
        Some(updates) => {
            let (source, channel) = updates.feedback_target();
            (source, channel.to_owned())
        }
        None => (APP_BUILD_SHA, about_display_channel(APP_BUILD_VERSION)),
    };
    Metadata {
        version: about_display_version(APP_BUILD_VERSION),
        build: APP_BUILD_VERSION.into(),
        source: source.into(),
        os: "linux".into(),
        os_version: linux_os_label(),
        arch: std::env::consts::ARCH.into(),
        channel,
    }
}

// Let the core reserve the network budget. The timer only tries while the
// player is active and releases the window and player on shutdown.
pub(super) fn install_notices(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    toast: &Rc<StatusToast>,
) {
    let window = window.downgrade();
    let state = Rc::downgrade(state);
    let toast = Rc::downgrade(toast);
    let mut last = None::<Instant>;
    glib::timeout_add_local(Duration::from_secs(5), move || {
        let (Some(window), Some(state), Some(toast)) =
            (window.upgrade(), state.upgrade(), toast.upgrade())
        else {
            return glib::ControlFlow::Break;
        };
        if !window.is_active() || last.is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
            return glib::ControlFlow::Continue;
        }
        let player = state.borrow();
        if player.private_session || player.feedback_window.upgrade().is_some() {
            return glib::ControlFlow::Continue;
        }
        let Some(dir) = player
            .settings
            .path()
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        else {
            return glib::ControlFlow::Continue;
        };
        last = Some(Instant::now());
        let generation = player.feedback_generation;
        let outbox = Arc::new(Outbox::new(dir));
        let worker = outbox.clone();
        drop(player);
        let window = window.downgrade();
        glib::spawn_future_local(async move {
            let Ok(Ok(items)) = gtk::gio::spawn_blocking(move || worker.release_notices()).await
            else {
                return;
            };
            let Some(window) = window.upgrade() else {
                return;
            };
            let player = state.borrow();
            if window.is_active()
                && !player.private_session
                && generation == player.feedback_generation
            {
                show_release_notice(&toast, outbox, items);
            }
        });
        glib::ControlFlow::Continue
    });
}

fn show_release_notice(toast: &StatusToast, outbox: Arc<Outbox>, items: Vec<Progress>) {
    if !toast.widget().reveals_child() && !items.is_empty() {
        toast.show_notice("A fix is ready to test. Open Send Feedback → My Feedback.");
        mark_seen(outbox, items);
    }
}

fn mark_seen(outbox: Arc<Outbox>, items: Vec<Progress>) {
    if items.iter().any(|item| item.state == Stage::Available) {
        glib::spawn_future_local(async move {
            let _ = gtk::gio::spawn_blocking(move || outbox.releases_seen(&items)).await;
        });
    }
}

pub(crate) fn open(parent: &gtk::ApplicationWindow, state: &Rc<RefCell<PlayerState>>) {
    if let Some(window) = state.borrow().feedback_window.upgrade() {
        window.present();
        return;
    }

    let source = state.borrow();
    let path = source
        .settings
        .path()
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty());
    let Some(path) = path else {
        show_error(parent, "Could not locate the feedback settings directory.");
        return;
    };
    let outbox = Arc::new(Outbox::new(path));
    let form = match outbox.form() {
        Ok(form) => form,
        Err(message) => {
            show_error(parent, message);
            return;
        }
    };
    let playback = match source.media_load_state {
        network_media::MediaLoadState::Idle => Playback::Idle,
        network_media::MediaLoadState::Loading => Playback::Loading,
        network_media::MediaLoadState::Playing => Playback::Playing,
        network_media::MediaLoadState::Failed => Playback::Error,
    };
    let own_video_plane = source.native_video_plane.is_some();
    let report_meta = report_metadata(
        form.draft.as_ref().map(|draft| &draft.report.meta),
        source.signed_appimage.as_deref(),
    );
    let diagnostics = Diagnostics {
        playback,
        fullscreen: parent.is_fullscreen(),
        width: parent.width().max(0) as u32,
        height: parent.height().max(0) as u32,
    };
    let appearance = source.settings.appearance_theme();
    drop(source);

    let window = gtk::Window::builder()
        .title("Send Feedback")
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(520)
        .build();
    window_frame::native_title(&window);
    {
        let mut player = state.borrow_mut();
        player.feedback_window.set(Some(&window));
        player.feedback_generation = player.feedback_generation.wrapping_add(1);
    }
    apply_settings_window_theme(&window, appearance);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_top(16);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);
    window.set_child(Some(&body));

    let controls = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.append(&controls);
    let text = gtk::TextView::new();
    text.set_wrap_mode(gtk::WrapMode::WordChar);
    let scroll = gtk::ScrolledWindow::builder()
        .min_content_height(100)
        .has_frame(true)
        .child(&text)
        .build();
    controls.append(&scroll);
    let description = label("Description");
    description.set_mnemonic_widget(Some(&text));
    controls.prepend(&description);

    let kind = gtk::DropDown::from_strings(&["Bug report", "Feature request"]);
    controls.append(&kind);
    let name = gtk::Entry::builder()
        .placeholder_text("Name or GitHub (optional)")
        .max_length(128)
        .build();
    controls.append(&name);
    let include_diagnostics = gtk::CheckButton::with_label("Include private diagnostics");
    include_diagnostics.set_active(true);
    controls.append(&include_diagnostics);
    let attachment = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let gallery = gallery::Gallery::new();
    attachment.append(&gallery.capture);
    attachment.append(&gallery.choose);
    controls.append(&attachment);
    controls.append(&gallery.row);
    let video = video::VideoButton::new(form.draft.as_ref().and_then(|d| d.report.video.clone()));
    controls.append(&video.button);
    controls.append(&label(form.privacy));

    let status = label("");
    status.set_selectable(true);
    body.append(&status);
    let link = gtk::LinkButton::with_label("", "Open Issue");
    link.set_halign(gtk::Align::Start);
    link.set_visible(false);
    body.append(&link);
    let displayed = form.history.clone();
    let displayed_outbox = outbox.clone();
    let my_feedback = MyFeedbackSection::new(outbox.clone(), form.history, status.clone());
    body.append(&my_feedback.root);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let discard = gtk::Button::with_label("Discard Saved Report");
    let close = gtk::Button::with_label("Close");
    let send = gtk::Button::with_label("Send");
    send.add_css_class("suggested-action");
    buttons.append(&discard);
    buttons.append(&close);
    buttons.append(&send);
    body.append(&buttons);

    let token = Rc::new(Cell::new(form.draft.as_ref().map(|draft| draft.token)));
    let mut invalid_gallery = false;
    let mut report_diagnostics = Some(diagnostics.clone());
    name.set_text(&form.reporter_name);
    discard.set_visible(token.get().is_some());
    if let Some(draft) = form.draft {
        text.buffer().set_text(&draft.report.text);
        name.set_text(&draft.report.reporter_name);
        kind.set_selected(u32::from(matches!(draft.report.kind, Kind::Feature)));
        include_diagnostics.set_active(draft.report.diagnostics.is_some());
        status.set_text(&draft.message);
        send.set_label("Retry");
        for frame in draft.report.screenshots() {
            if gallery.append(frame.clone()).is_err() {
                status.set_text("Cannot preview a saved screenshot. Copy your text before discarding this draft.");
                send.set_sensitive(false);
                invalid_gallery = true;
                break;
            }
        }
        report_diagnostics = draft.report.diagnostics;
    }

    let owner = parent.downgrade();
    if !invalid_gallery {
        gallery.connect_picker(&window, &status, &send);
        let (token, outbox) = (token.clone(), outbox.clone());
        video.connect(&window, &controls, &status, &send, &discard, move || {
            let (token, outbox) = (token.clone(), outbox.clone());
            async move {
                if let Some(id) = token.get() {
                    let next = gtk::gio::spawn_blocking(move || outbox.detach_video(id))
                        .await
                        .map_err(|_| "Could not update the draft.")??;
                    token.set(Some(next));
                }
                Ok(())
            }
        });
    } else {
        attachment.set_sensitive(false);
        gallery.row.set_sensitive(false);
        video.button.set_sensitive(false);
    }
    gallery.capture.connect_clicked({
        let status = status.clone();
        let weak = Rc::downgrade(&gallery);
        move |_| {
            let (Some(player), Some(gallery)) = (owner.upgrade(), weak.upgrade()) else {
                return;
            };
            match capture_window(&player).and_then(|data| gallery.append(data)) {
                Ok(()) => status.set_text(if own_video_plane {
                    "Screenshot attached. The separate video layer is omitted."
                } else {
                    "Player window screenshot attached."
                }),
                Err(message) => status.set_text(message),
            }
        }
    });
    let busy = Rc::new(Cell::new(false));
    window.connect_close_request({
        let busy = busy.clone();
        let my_feedback = my_feedback.clone();
        move |_| {
            if busy.get() {
                glib::Propagation::Stop
            } else {
                my_feedback.mark_closed();
                glib::Propagation::Proceed
            }
        }
    });
    close.connect_clicked({
        let window = window.downgrade();
        move |_| {
            if let Some(window) = window.upgrade() {
                window.close()
            }
        }
    });
    discard.connect_clicked({
        let window = window.downgrade();
        let (outbox, token, status) = (outbox.clone(), token.clone(), status.clone());
        move |_| match token.get().map(|id| outbox.discard(id)) {
            Some(Ok(())) => {
                if let Some(window) = window.upgrade() {
                    window.close()
                }
            }
            Some(Err(message)) => status.set_text(message),
            None => {}
        }
    });
    send.connect_clicked({
        let (send, discard, close) = (send.downgrade(), discard.downgrade(), close.downgrade());
        let text = text.buffer();
        move |_| {
            let (Some(send), Some(discard), Some(close)) =
                (send.upgrade(), discard.upgrade(), close.upgrade())
            else {
                return;
            };
            if busy.replace(true) {
                return;
            }
            controls.set_sensitive(false);
            send.set_sensitive(false);
            close.set_sensitive(false);
            discard.set_sensitive(false);
            status.set_text("Sending…");
            let buffer = &text;
            let (screenshot, extra_screenshots) = gallery.selection();
            let report = Report {
                text: buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), true)
                    .to_string(),
                kind: if kind.selected() == 0 {
                    Kind::Bug
                } else {
                    Kind::Feature
                },
                reporter_name: name.text().to_string(),
                meta: report_meta.clone(),
                diagnostics: include_diagnostics.is_active().then(|| {
                    report_diagnostics
                        .clone()
                        .unwrap_or_else(|| diagnostics.clone())
                }),
                screenshot,
                extra_screenshots,
                video: video.selection(),
            };
            let (outbox, reload_outbox, previous) = (outbox.clone(), outbox.clone(), token.get());
            let (busy, status, link, token, controls, my_feedback) = (
                busy.clone(),
                status.clone(),
                link.clone(),
                token.clone(),
                controls.clone(),
                my_feedback.clone(),
            );
            glib::spawn_future_local(async move {
                let result = gtk::gio::spawn_blocking(move || outbox.submit(previous, report))
                    .await
                    .unwrap_or_else(|_| {
                        Err(SendFailure::from(
                            "Sending was interrupted. Reopen Feedback to check the saved report.",
                        ))
                    });
                busy.set(false);
                close.set_sensitive(true);
                match result {
                    Ok(receipt) => {
                        let mut message = String::from("Feedback sent.");
                        if let Some(warning) = receipt.history_warning {
                            message.push(' ');
                            message.push_str(warning);
                        }
                        link.set_uri(&receipt.issue_url);
                        link.set_visible(true);
                        send.set_visible(false);
                        discard.set_visible(false);
                        match reload_outbox.form() {
                            Ok(fresh) => my_feedback.reload_from(fresh.history),
                            Err(_) => message.push_str(
                                " Could not refresh My Feedback. Reopen Feedback to try again.",
                            ),
                        }
                        status.set_text(&message);
                    }
                    Err(failure) => {
                        status.set_text(failure.message);
                        if let Some(id) = failure.token {
                            token.set(Some(id));
                            discard.set_visible(true);
                            send.set_label("Retry");
                        }
                        controls.set_sensitive(true);
                        send.set_sensitive(true);
                        discard.set_sensitive(true);
                    }
                }
            });
        }
    });
    window.present();
    mark_seen(displayed_outbox, displayed);
    text.grab_focus();
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

fn show_error(parent: &gtk::ApplicationWindow, message: &str) {
    gtk::AlertDialog::builder()
        .message(message)
        .build()
        .show(Some(parent));
}

fn capture_window(parent: &gtk::ApplicationWindow) -> Result<String, &'static str> {
    const UNAVAILABLE: &str = "The player window is not available to capture.";
    let width = parent.width();
    let height = parent.height();
    if width <= 0 || height <= 0 || width > 4096 || height > 4096 {
        return Err("Resize the player window before capturing a screenshot.");
    }
    let snapshot = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(parent)).snapshot(
        &snapshot,
        f64::from(width),
        f64::from(height),
    );
    let node = snapshot.to_node().ok_or(UNAVAILABLE)?;
    let renderer = parent.renderer().ok_or(UNAVAILABLE)?;
    let texture = renderer.render_texture(&node, None);
    let bytes = texture.save_to_png_bytes();
    Report::encode_screenshot(bytes.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_progress(
        issue_number: u64,
        state: Stage,
        revision: u32,
        version: Option<&str>,
    ) -> Progress {
        Progress {
            issue_number,
            state,
            revision,
            version: version.map(str::to_owned),
        }
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn release_toast_keeps_other_notices_and_shows_no_report_details() {
        crate::tests::on_gtk_thread(|| {
            let dir = okp_test_fixtures::unique_temp_dir("feedback-release");
            let outbox = Arc::new(Outbox::loopback(dir.path(), 1));
            let toast = StatusToast::new();
            let release = sample_progress(17, Stage::Available, 2, Some("1.2.3"));
            show_release_notice(&toast, outbox.clone(), vec![]);
            assert!(!toast.widget().reveals_child());
            toast.show_notice("Already showing");
            show_release_notice(&toast, outbox.clone(), vec![release.clone()]);
            assert_eq!(toast.label.text().as_str(), "Already showing");
            let clear = StatusToast::new();
            show_release_notice(&clear, outbox, vec![release]);
            assert!(clear.widget().reveals_child());
            assert_eq!(
                clear.label.text().as_str(),
                "A fix is ready to test. Open Send Feedback → My Feedback."
            );
        });
    }

    #[test]
    fn my_feedback_formats_all_stages_in_english() {
        assert_eq!(
            format_progress(&sample_progress(17, Stage::Received, 0, None)),
            "#17 · Received"
        );
        assert_eq!(
            format_progress(&sample_progress(17, Stage::InProgress, 1, None)),
            "#17 · In progress"
        );
        assert_eq!(
            format_progress(&sample_progress(17, Stage::Available, 2, Some("1.2.3"))),
            "#17 · Available in 1.2.3"
        );
        assert_eq!(
            format_progress(&sample_progress(17, Stage::Verified, 3, Some("1.2.3"))),
            "#17 · Verified in 1.2.3"
        );
        assert_eq!(
            format_progress(&sample_progress(17, Stage::Returned, 3, Some("1.2.3"))),
            "#17 · Returned for 1.2.3"
        );
    }

    #[test]
    fn my_feedback_state_guards_revision_regression_and_in_flight_duplicates() {
        let initial = sample_progress(17, Stage::Available, 2, Some("1.2.3"));
        let mut state = MyFeedbackState::new(vec![initial.clone()]);
        let op1 = state
            .begin_request(17)
            .expect("first request for issue 17 should start");
        assert!(state.is_busy(17));
        assert_eq!(state.begin_request(17), None);

        // Stale revision must be rejected without mutating the displayed progress.
        let stale = sample_progress(17, Stage::InProgress, 1, None);
        assert_eq!(
            state.finish_request(17, op1, Ok(stale)),
            RequestOutcome::Error(CHANGED)
        );
        assert!(!state.is_busy(17));
        assert_eq!(state.items, vec![initial.clone()]);

        // Same revision with different state must also be rejected.
        let op2 = state
            .begin_request(17)
            .expect("second request should start");
        let conflicting = sample_progress(17, Stage::Verified, 2, Some("1.2.3"));
        assert_eq!(
            state.finish_request(17, op2, Ok(conflicting)),
            RequestOutcome::Error(CHANGED)
        );
        assert_eq!(state.items, vec![initial]);

        // Higher revision updates cleanly.
        let op3 = state.begin_request(17).expect("third request should start");
        let returned = sample_progress(17, Stage::Returned, 3, Some("1.2.3"));
        assert_eq!(
            state.finish_request(17, op3, Ok(returned.clone())),
            RequestOutcome::Updated(returned.clone())
        );
        assert_eq!(state.items, vec![returned]);
    }

    #[test]
    fn my_feedback_state_discards_late_reply_after_forget_or_close() {
        let initial = sample_progress(17, Stage::Received, 0, None);
        let updated = sample_progress(17, Stage::Available, 2, Some("1.2.3"));

        let mut forgotten = MyFeedbackState::new(vec![initial.clone()]);
        let op = forgotten.begin_request(17).expect("request should start");
        assert!(forgotten.forget(17));
        assert!(forgotten.is_empty());
        assert_eq!(
            forgotten.finish_request(17, op, Ok(updated.clone())),
            RequestOutcome::Ignored
        );
        assert!(forgotten.is_empty());

        let mut closed = MyFeedbackState::new(vec![initial]);
        let op = closed.begin_request(17).expect("request should start");
        closed.mark_closed();
        assert_eq!(closed.begin_request(17), None);
        assert_eq!(
            closed.finish_request(17, op, Ok(updated)),
            RequestOutcome::Ignored
        );
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn my_feedback_gtk_widget_refresh_conflict_answer_forget_and_close_without_network() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

        let scratch = okp_test_fixtures::unique_temp_dir("gtk-my-feedback");
        let report_id = "11111111-1111-4111-8111-111111111111";
        let ticket = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_secs();
        let initial_file = serde_json::json!({
            "reporter_name": "",
            "draft": null,
            "install_id": "22222222-2222-4222-8222-222222222222",
            "history": [{
                "report_id": report_id,
                "ticket": ticket,
                "created": now_secs,
                "progress": {
                    "issue_number": 17,
                    "state": "received",
                    "revision": 0
                }
            }]
        });
        std::fs::write(
            scratch.path().join("feedback-test.json"),
            serde_json::to_vec(&initial_file).expect("valid json"),
        )
        .expect("write feedback-test.json");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let request_count = Arc::new(AtomicUsize::new(0));
        let recorded_bodies = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let (hold_entered_tx, hold_entered_rx) = mpsc::channel::<()>();
        let (hold_release_tx, hold_release_rx) = mpsc::channel::<()>();

        let server_count = Arc::clone(&request_count);
        let server_bodies = Arc::clone(&recorded_bodies);
        let server = std::thread::spawn(move || {
            for step in 0..4usize {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut raw = Vec::new();
                let mut chunk = [0u8; 1024];
                let header_end = loop {
                    let n = stream.read(&mut chunk).expect("read request headers");
                    assert!(n > 0, "unexpected EOF reading headers");
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&raw[..header_end]);
                let content_length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_length {
                    let n = stream.read(&mut chunk).expect("read request body");
                    assert!(n > 0, "unexpected EOF reading body");
                    raw.extend_from_slice(&chunk[..n]);
                }
                let parsed: serde_json::Value =
                    serde_json::from_slice(&raw[header_end..header_end + content_length])
                        .expect("json body");
                assert_eq!(parsed["report_id"], report_id);
                assert_eq!(parsed["ticket"], ticket);
                server_bodies.lock().expect("lock").push(parsed);
                server_count.fetch_add(1, Ordering::SeqCst);

                let (status_line, response_body) = match step {
                    0 => (
                        "HTTP/1.1 200 OK",
                        r#"{"issue_number":17,"state":"available","revision":2,"version":"1.2.3"}"#,
                    ),
                    1 => ("HTTP/1.1 409 Conflict", r#"{"error":"revision mismatch"}"#),
                    2 => (
                        "HTTP/1.1 200 OK",
                        r#"{"issue_number":17,"state":"returned","revision":3,"version":"1.2.3"}"#,
                    ),
                    _ => {
                        let _ = hold_entered_tx.send(());
                        let _ = hold_release_rx.recv_timeout(Duration::from_secs(5));
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"issue_number":17,"state":"verified","revision":4,"version":"1.2.3"}"#,
                        )
                    }
                };
                let reply = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let dir = scratch.path().to_path_buf();
        let req_count_ui = Arc::clone(&request_count);
        crate::tests::on_gtk_thread(move || {
            fn find_button(root: &gtk::Widget, text: &str) -> Option<gtk::Button> {
                if let Ok(button) = root.clone().downcast::<gtk::Button>()
                    && button.label().as_deref() == Some(text)
                {
                    return Some(button);
                }
                let mut child = root.first_child();
                while let Some(widget) = child {
                    if let Some(found) = find_button(&widget, text) {
                        return Some(found);
                    }
                    child = widget.next_sibling();
                }
                None
            }

            fn all_labels(root: &gtk::Widget, out: &mut Vec<String>) {
                if let Ok(lbl) = root.clone().downcast::<gtk::Label>() {
                    out.push(lbl.text().to_string());
                }
                let mut child = root.first_child();
                while let Some(widget) = child {
                    all_labels(&widget, out);
                    child = widget.next_sibling();
                }
            }

            fn pump_until(mut cond: impl FnMut() -> bool) {
                let ctx = glib::MainContext::default();
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cond() {
                    assert!(Instant::now() < deadline, "timed out waiting for GTK state");
                    if !ctx.iteration(false) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }

            let outbox = Arc::new(Outbox::loopback(&dir, port));
            let form = outbox.form().expect("local form read");
            assert_eq!(req_count_ui.load(Ordering::SeqCst), 0);

            let window = gtk::Window::new();
            let status = label("");
            let section = MyFeedbackSection::new(outbox, form.history, status.clone());
            window.set_child(Some(&section.root));
            {
                let section = section.clone();
                window.connect_close_request(move |_| {
                    section.mark_closed();
                    glib::Propagation::Proceed
                });
            }

            // Initial state: no network calls, Received shown, no answer buttons.
            let mut labels = Vec::new();
            all_labels(section.list.upcast_ref(), &mut labels);
            assert!(labels.iter().any(|l| l == "#17 · Received"));
            assert!(find_button(section.list.upcast_ref(), "Yes, fixed").is_none());
            assert_eq!(req_count_ui.load(Ordering::SeqCst), 0);

            // 1) Refresh off UI thread -> Available in 1.2.3.
            find_button(section.list.upcast_ref(), "Refresh")
                .expect("Refresh button")
                .emit_clicked();
            pump_until(|| find_button(section.list.upcast_ref(), "Yes, fixed").is_some());
            assert_eq!(req_count_ui.load(Ordering::SeqCst), 1);

            // 2) Answer receives 409 conflict -> error shown, Available row preserved.
            find_button(section.list.upcast_ref(), "Yes, fixed")
                .expect("Yes, fixed button")
                .emit_clicked();
            pump_until(|| status.text().as_str() == CHANGED);
            assert_eq!(req_count_ui.load(Ordering::SeqCst), 2);
            assert!(find_button(section.list.upcast_ref(), "Still broken").is_some());

            // 3) Answer Still broken -> Returned for 1.2.3, answer buttons hidden.
            find_button(section.list.upcast_ref(), "Still broken")
                .expect("Still broken button")
                .emit_clicked();
            pump_until(|| {
                let mut ls = Vec::new();
                all_labels(section.list.upcast_ref(), &mut ls);
                ls.iter().any(|l| l == "#17 · Returned for 1.2.3")
            });
            assert!(find_button(section.list.upcast_ref(), "Yes, fixed").is_none());
            assert_eq!(req_count_ui.load(Ordering::SeqCst), 3);

            // 4) Start Refresh, then click Remove while in-flight -> row stays gone even after late 200.
            find_button(section.list.upcast_ref(), "Refresh")
                .expect("Refresh button")
                .emit_clicked();
            pump_until(|| hold_entered_rx.try_recv().is_ok());
            find_button(section.list.upcast_ref(), "Remove")
                .expect("Remove button")
                .emit_clicked();
            assert!(!section.root.is_visible());
            assert!(section.state.borrow().is_empty());
            hold_release_tx.send(()).expect("release server");
            let settle = Instant::now() + Duration::from_millis(150);
            let ctx = glib::MainContext::default();
            while Instant::now() < settle {
                if !ctx.iteration(false) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            assert!(!section.root.is_visible());
            assert!(section.state.borrow().is_empty());

            // 5) Closing window triggers zero additional network requests.
            window.close();
            while ctx.iteration(false) {}
            assert_eq!(req_count_ui.load(Ordering::SeqCst), 4);
        });

        server.join().expect("server thread finished");
        let saved = std::fs::read_to_string(scratch.path().join("feedback-test.json"))
            .expect("read feedback-test.json");
        assert!(!saved.contains(ticket));
        assert!(!saved.contains(report_id));
        let bodies = recorded_bodies.lock().expect("lock");
        assert_eq!(bodies.len(), 4);
        assert_eq!(bodies[0]["action"], "status");
        assert_eq!(bodies[1]["action"], "verified");
        assert_eq!(bodies[1]["revision"], 2);
        assert_eq!(bodies[1]["version"], "1.2.3");
        assert_eq!(bodies[2]["action"], "returned");
        assert_eq!(bodies[2]["revision"], 2);
        assert_eq!(bodies[2]["version"], "1.2.3");
        assert_eq!(bodies[3]["action"], "status");
    }
}

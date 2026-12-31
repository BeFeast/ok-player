use super::*;
use okp_core::feedback::{
    Diagnostics, Kind, MediaDetails, Metadata, Outbox, Playback, Report, SendFailure,
};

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
    let (mpv_version, ffmpeg_version) = source
        .mpv
        .as_ref()
        .map(Mpv::observed_runtime_versions)
        .unwrap_or_default();
    let revision = env!("OKP_UPDATE_SOURCE_SHA");
    let update_channel = source.signed_appimage.as_ref().map_or_else(
        || effective_update_channel(source.settings.update_channel()).as_setting(),
        |updater| updater.selected_channel().name(),
    );
    let meta = Metadata {
        version: about_display_version(APP_BUILD_VERSION),
        build: APP_BUILD_VERSION.into(),
        source: if revision.is_empty() {
            APP_BUILD_SHA
        } else {
            revision
        }
        .into(),
        os: "linux".into(),
        os_version: linux_os_label(),
        arch: std::env::consts::ARCH.into(),
        channel: about_display_channel(APP_BUILD_VERSION),
        test_build: None,
        install_kind: Some(source.linux_update.install_kind().as_str().into()),
        update_channel: Some(update_channel.into()),
        mpv_version,
        ffmpeg_version,
    };
    let diagnostics = Diagnostics {
        playback,
        fullscreen: parent.is_fullscreen(),
        width: parent.width().max(0) as u32,
        height: parent.height().max(0) as u32,
        opening: None,
    };
    let media = source
        .current_file
        .as_ref()
        .filter(|path| path.is_absolute())
        .map(|path| MediaDetails {
            title: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            local_path: Some(path.to_string_lossy().into_owned()),
        });
    drop(source);

    let window = gtk::Window::builder()
        .title("Send Feedback")
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(520)
        .build();
    window_frame::native_title(&window);
    state.borrow().feedback_window.set(Some(&window));
    apply_native_window_theme(&window);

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
    let include_media =
        gtk::CheckButton::with_label("Include current local media title and path privately");
    controls.append(&include_media);
    let attachment = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let capture = gtk::Button::with_label("Capture Player Window");
    let choose = gtk::Button::with_label("Attach Image…");
    choose.set_tooltip_text(Some("Choose an image, or paste one with Ctrl+V"));
    let remove = gtk::Button::with_label("Remove Screenshot");
    let thumbnail = gtk::Picture::new();
    thumbnail.set_size_request(112, 64);
    thumbnail.set_content_fit(gtk::ContentFit::Contain);
    thumbnail.set_visible(false);
    remove.set_visible(false);
    attachment.append(&capture);
    attachment.append(&choose);
    controls.append(&attachment);
    let paste_hint = label("Or paste a screenshot with Ctrl+V.");
    paste_hint.add_css_class("dim-label");
    controls.append(&paste_hint);
    let attached = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    attached.append(&thumbnail);
    attached.append(&remove);
    controls.append(&attached);
    controls.append(&label(form.privacy));

    let status = label("");
    status.set_selectable(true);
    body.append(&status);
    let link = gtk::LinkButton::with_label("", "Open Issue");
    link.set_halign(gtk::Align::Start);
    link.set_visible(false);
    body.append(&link);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let discard = gtk::Button::with_label("Discard Saved Report");
    let close = gtk::Button::with_label("Close");
    let send = gtk::Button::with_label(form.send_label);
    send.add_css_class("suggested-action");
    buttons.append(&discard);
    buttons.append(&close);
    buttons.append(&send);
    body.append(&buttons);

    let token = Rc::new(Cell::new(form.draft.as_ref().map(|draft| draft.token)));
    let screenshot = Rc::new(RefCell::new(None::<String>));
    let mut report_meta = meta;
    let mut report_diagnostics = Some(diagnostics.clone());
    let mut report_media = media;
    name.set_text(&form.reporter_name);
    discard.set_visible(token.get().is_some());
    if let Some(draft) = form.draft {
        text.buffer().set_text(&draft.report.text);
        name.set_text(&draft.report.reporter_name);
        kind.set_selected(u32::from(matches!(draft.report.kind, Kind::Feature)));
        include_diagnostics.set_active(draft.report.diagnostics.is_some());
        status.set_text(&draft.message);
        if let Ok(Some(png)) = draft.report.screenshot_bytes()
            && let Ok(image) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(png))
        {
            screenshot.replace(draft.report.screenshot);
            thumbnail.set_paintable(Some(&image));
            thumbnail.set_visible(true);
            remove.set_visible(true);
        }
        report_meta = draft.report.meta;
        report_diagnostics = draft.report.diagnostics;
        report_media = draft.report.media;
        include_media.set_active(report_media.is_some());
    }

    include_media.set_sensitive(report_media.is_some());

    let attach = Rc::new({
        let (status, screenshot, thumbnail, remove, owner) = (
            status.clone(),
            screenshot.clone(),
            thumbnail.clone(),
            remove.clone(),
            parent.downgrade(),
        );
        move |image: &gdk::Texture, message: &str| match encode_attachment(
            image,
            owner.upgrade().as_ref(),
        ) {
            Ok(data) => {
                screenshot.replace(Some(data));
                thumbnail.set_paintable(Some(image));
                thumbnail.set_visible(true);
                remove.set_visible(true);
                status.set_text(message);
            }
            Err(message) => status.set_text(message),
        }
    });
    let owner = parent.downgrade();
    capture.connect_clicked({
        let (status, attach, state) = (status.clone(), attach.clone(), Rc::clone(state));
        move |button| {
            let (owner, status, attach, button) = (
                owner.clone(),
                status.clone(),
                attach.clone(),
                button.clone(),
            );
            button.set_sensitive(false);
            request_frame(&state, own_video_plane, move |frame| {
                button.set_sensitive(true);
                let Some(player) = owner.upgrade() else {
                    return;
                };
                match capture_window(&player, frame) {
                    Ok(image) => attach(&image, "Player window screenshot attached."),
                    Err(message) => status.set_text(message),
                }
            });
        }
    });
    choose.connect_clicked({
        let (window, status, attach) = (window.downgrade(), status.clone(), attach.clone());
        move |_| {
            let images = gtk::FileFilter::new();
            images.set_name(Some("Images"));
            images.add_mime_type("image/*");
            let dialog = gtk::FileDialog::builder()
                .title("Attach Image")
                .accept_label("Attach")
                .default_filter(&images)
                .modal(true)
                .build();
            let (status, attach) = (status.clone(), attach.clone());
            dialog.open(
                window.upgrade().as_ref(),
                None::<&gtk::gio::Cancellable>,
                move |result| match result.map(|file| gdk::Texture::from_file(&file)) {
                    Ok(Ok(image)) => attach(&image, "Image attached."),
                    Ok(Err(_)) => status.set_text("This file is not an image OK Player can read."),
                    Err(error) if error.matches(gtk::DialogError::Dismissed) => {}
                    Err(_) => status.set_text("Could not open the file chooser."),
                },
            );
        }
    });
    // Ahead of the text field, which would swallow Ctrl+V and paste nothing for an image.
    let paste = gtk::EventControllerKey::new();
    paste.set_propagation_phase(gtk::PropagationPhase::Capture);
    paste.connect_key_pressed({
        let (status, attach, controls) = (status.clone(), attach.clone(), controls.clone());
        move |controller, key, keycode, modifiers| {
            let ctrl_only = modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                && !modifiers.intersects(
                    gdk::ModifierType::SHIFT_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK,
                );
            if !ctrl_only
                || !controls.is_sensitive()
                || crate::keyboard::key_press(controller, key, keycode, modifiers).key()
                    != Some("v")
            {
                return glib::Propagation::Proceed;
            }
            let clipboard = controls.clipboard();
            if !holds_image(&clipboard.formats()) {
                return glib::Propagation::Proceed;
            }
            let (status, attach) = (status.clone(), attach.clone());
            clipboard.read_texture_async(
                None::<&gtk::gio::Cancellable>,
                move |result| match result {
                    Ok(Some(image)) => attach(&image, "Pasted image attached."),
                    _ => status.set_text("Could not read the image from the clipboard."),
                },
            );
            glib::Propagation::Stop
        }
    });
    window.add_controller(paste);
    remove.connect_clicked({
        let (screenshot, thumbnail) = (screenshot.clone(), thumbnail.clone());
        move |button| {
            screenshot.replace(None);
            thumbnail.set_paintable(None::<&gdk::Paintable>);
            thumbnail.set_visible(false);
            button.set_visible(false);
        }
    });
    let busy = Rc::new(Cell::new(false));
    window.connect_close_request({
        let busy = busy.clone();
        move |_| {
            if busy.get() {
                glib::Propagation::Stop
            } else {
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
                media: if include_media.is_active() {
                    report_media.clone()
                } else {
                    None
                },
                recent_logs: None,
                screenshot: screenshot.borrow().clone(),
            };
            let (outbox, previous) = (outbox.clone(), token.get());
            let (busy, status, link, token, controls) = (
                busy.clone(),
                status.clone(),
                link.clone(),
                token.clone(),
                controls.clone(),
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
                        status.set_text("Feedback sent.");
                        link.set_uri(&receipt.issue_url);
                        link.set_visible(true);
                        send.set_visible(false);
                        discard.set_visible(false);
                    }
                    Err(failure) => {
                        status.set_text(failure.message);
                        if let Some(id) = failure.token {
                            token.set(Some(id));
                            discard.set_visible(true);
                        }
                        if let Some(label) = failure.send_label {
                            send.set_label(label);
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

/// Copied text wins: a browser selection offers both, and the field wants the words.
fn holds_image(formats: &gdk::ContentFormats) -> bool {
    let mimes = formats.mime_types();
    formats.contains_type(gdk::Texture::static_type())
        || (mimes.iter().any(|mime| mime.starts_with("image/"))
            && !mimes.iter().any(|mime| mime.starts_with("text/plain")))
}

/// A video frame asked of libmpv for one feedback screenshot.
pub(crate) struct PendingFrame {
    request_id: u64,
    done: Box<dyn FnOnce(Option<okp_mpv::RawScreenshot>)>,
}

/// Longest a screenshot waits for its video frame before it goes without one.
const FRAME_TIMEOUT: Duration = Duration::from_millis(1500);

/// Hand `done` the current video frame, or `None` when there is none to add. The native video
/// plane lies under the GTK surface, so a snapshot of the window alone has a hole there.
fn request_frame(
    state: &Rc<RefCell<PlayerState>>,
    own_video_plane: bool,
    done: impl FnOnce(Option<okp_mpv::RawScreenshot>) + 'static,
) {
    // The screenshot coordinator counts its ids up from the bottom; these come from the top.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    let request_id = NEXT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    let asked = own_video_plane
        && state.borrow().media_load_state == network_media::MediaLoadState::Playing
        && state.borrow().mpv.as_ref().is_some_and(|mpv| {
            mpv.screenshot_raw_async_with_userdata(true, request_id)
                .is_ok()
        });
    if !asked {
        done(None);
        return;
    }
    state.borrow_mut().feedback_frame = Some(PendingFrame {
        request_id,
        done: Box::new(done),
    });
    {
        let state = state.borrow();
        if let Some(render_loop) = state.native_render_loop.as_ref() {
            render_loop.render_for_screenshot();
        }
        crate::mpv_bridge::request_video_redraw(&state);
    }
    let state = Rc::clone(state);
    glib::timeout_add_local_once(FRAME_TIMEOUT, move || {
        fail_frame(&state, request_id);
    });
}

/// Deliver a raw frame to the feedback form that asked for it; any other frame comes back.
pub(crate) fn take_frame(
    state: &Rc<RefCell<PlayerState>>,
    request_id: u64,
    frame: Option<okp_mpv::RawScreenshot>,
) -> Option<okp_mpv::RawScreenshot> {
    let pending = state
        .borrow_mut()
        .feedback_frame
        .take_if(|pending| pending.request_id == request_id);
    match pending {
        Some(pending) => {
            (pending.done)(frame);
            None
        }
        None => frame,
    }
}

/// Finish the feedback screenshot without a frame. False when the request is not its own.
pub(crate) fn fail_frame(state: &Rc<RefCell<PlayerState>>, request_id: u64) -> bool {
    let ours = state
        .borrow()
        .feedback_frame
        .as_ref()
        .is_some_and(|pending| pending.request_id == request_id);
    if ours {
        take_frame(state, request_id, None);
    }
    ours
}

fn frame_texture(frame: okp_mpv::RawScreenshot) -> Option<gdk::Texture> {
    let (width, height) = (
        i32::try_from(frame.width).ok()?,
        i32::try_from(frame.height).ok()?,
    );
    let mut pixels = frame.bgr0;
    if width == 0 || height == 0 || pixels.len() < frame.stride * frame.height as usize {
        return None;
    }
    // The fourth byte is unused padding, not transparency.
    pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    Some(
        gdk::MemoryTexture::new(
            width,
            height,
            gdk::MemoryFormat::B8g8r8a8,
            &glib::Bytes::from_owned(pixels),
            frame.stride,
        )
        .upcast(),
    )
}

/// The picture fitted into the window, centred, as the player shows it.
fn fit_frame(window: (f32, f32), frame: (f32, f32)) -> gtk::graphene::Rect {
    let scale = (window.0 / frame.0).min(window.1 / frame.1);
    let (width, height) = (frame.0 * scale, frame.1 * scale);
    gtk::graphene::Rect::new(
        (window.0 - width) / 2.0,
        (window.1 - height) / 2.0,
        width,
        height,
    )
}

/// Encode an attachment, scaling it down when the PNG is over the report's limit: a 4K desktop
/// screenshot usually is.
fn encode_attachment(
    image: &gdk::Texture,
    renderer: Option<&gtk::ApplicationWindow>,
) -> Result<String, &'static str> {
    let mut result = Report::encode_screenshot(image.save_to_png_bytes().as_ref());
    let Some(renderer) = renderer.and_then(|window| window.renderer()) else {
        return result;
    };
    let (width, height) = (image.width() as f32, image.height() as f32);
    for edge in [2560.0_f32, 1920.0, 1280.0] {
        if result.is_ok() {
            break;
        }
        let scale = edge / width.max(height);
        if scale >= 1.0 {
            continue;
        }
        let bounds = gtk::graphene::Rect::new(0.0, 0.0, width * scale, height * scale);
        let snapshot = gtk::Snapshot::new();
        snapshot.append_texture(image, &bounds);
        if let Some(node) = snapshot.to_node() {
            let scaled = renderer.render_texture(&node, Some(&bounds));
            result = Report::encode_screenshot(scaled.save_to_png_bytes().as_ref());
        }
    }
    result
}

fn capture_window(
    parent: &gtk::ApplicationWindow,
    frame: Option<okp_mpv::RawScreenshot>,
) -> Result<gdk::Texture, &'static str> {
    const UNAVAILABLE: &str = "The player window is not available to capture.";
    let width = parent.width();
    let height = parent.height();
    if width <= 0 || height <= 0 || width > 4096 || height > 4096 {
        return Err("Resize the player window before capturing a screenshot.");
    }
    let snapshot = gtk::Snapshot::new();
    let bounds = gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
    if let Some(frame) = frame.and_then(frame_texture) {
        snapshot.append_color(&gdk::RGBA::BLACK, &bounds);
        let area = fit_frame(
            (width as f32, height as f32),
            (frame.width() as f32, frame.height() as f32),
        );
        snapshot.append_texture(&frame, &area);
    }
    gtk::WidgetPaintable::new(Some(parent)).snapshot(
        &snapshot,
        f64::from(width),
        f64::from(height),
    );
    let node = snapshot.to_node().ok_or(UNAVAILABLE)?;
    let renderer = parent.renderer().ok_or(UNAVAILABLE)?;
    Ok(renderer.render_texture(&node, Some(&bounds)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32) -> okp_mpv::RawScreenshot {
        okp_mpv::RawScreenshot {
            width,
            height,
            stride: width as usize * 4,
            // Blue, with the padding byte libmpv leaves at zero.
            bgr0: [255, 0, 0, 0].repeat((width * height) as usize),
        }
    }

    #[test]
    fn a_frame_goes_to_the_form_that_asked_and_every_other_one_comes_back() {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let got = Rc::new(RefCell::new(Vec::new()));
        let ask = |request_id| {
            let got = Rc::clone(&got);
            state.borrow_mut().feedback_frame = Some(PendingFrame {
                request_id,
                done: Box::new(move |frame| got.borrow_mut().push(frame.map(|f| f.width))),
            });
        };

        ask(9);
        assert!(take_frame(&state, 4, Some(frame(2, 2))).is_some());
        assert!(!fail_frame(&state, 4));
        assert!(got.borrow().is_empty());

        assert!(take_frame(&state, 9, Some(frame(6, 2))).is_none());
        assert_eq!(*got.borrow(), [Some(6)]);
        assert!(
            !fail_frame(&state, 9),
            "the timeout finds nothing to finish"
        );

        ask(8);
        assert!(fail_frame(&state, 8));
        assert_eq!(*got.borrow(), [Some(6), None]);
    }

    #[test]
    fn the_frame_is_fitted_and_centred_in_the_window() {
        let area = fit_frame((960.0, 1000.0), (1920.0, 1080.0));
        assert_eq!((area.x(), area.width()), (0.0, 960.0));
        assert_eq!((area.y(), area.height()), (230.0, 540.0));
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_diagnostics_label_is_light_only_where_gtk_paints_the_window_dark() {
        use okp_core::settings::{ResolvedAppearance, ResolvedPalette};

        crate::tests::on_gtk_thread(|| {
            let _css = crate::tests::AppStylesheet::install();
            let gtk_settings = gtk::Settings::default().expect("a test display");
            let before = gtk_settings.is_gtk_application_prefer_dark_theme();
            let is_light = |ink: gdk::RGBA| (ink.red() + ink.green() + ink.blue()) / 3.0 > 0.5;
            for gtk_dark in [false, true] {
                gtk_settings.set_gtk_application_prefer_dark_theme(gtk_dark);
                for active in [ResolvedPalette::AzureLight, ResolvedPalette::Scope] {
                    crate::palette::set_active_appearance(ResolvedAppearance {
                        light_palette: ResolvedPalette::AzureLight,
                        dark_palette: ResolvedPalette::Scope,
                        active,
                    });
                    let window = gtk::Window::new();
                    let diagnostics = gtk::CheckButton::with_label("Include private diagnostics");
                    window.set_child(Some(&diagnostics));
                    window_frame::native_title(&window);
                    let gtk_ink = is_light(window.color());
                    assert_eq!(gtk_ink, gtk_dark, "GTK paints the window as asked");

                    apply_native_window_theme(&window);
                    window.present();
                    crate::tests::settle_main_loop(20);
                    assert_eq!(
                        is_light(diagnostics.color()),
                        gtk_ink,
                        "GTK dark {gtk_dark}, palette {active:?}"
                    );
                    window.destroy();
                }
            }
            gtk_settings.set_gtk_application_prefer_dark_theme(before);
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn ctrl_v_takes_an_image_and_leaves_copied_words_to_the_text_field() {
        crate::tests::on_gtk_thread(|| {
            let holds = |mimes: &[&str]| holds_image(&gdk::ContentFormats::new(mimes));
            assert!(holds(&["image/png"]));
            assert!(!holds(&["text/plain;charset=utf-8"]));
            assert!(!holds(&["text/plain", "image/png"]));
            assert!(holds_image(&gdk::ContentFormats::for_type(
                gdk::Texture::static_type()
            )));
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_screenshot_holds_the_video_and_an_oversized_image_is_scaled_down() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder()
                .default_width(320)
                .default_height(180)
                .decorated(false)
                .build();
            // Like the player: a see-through surface over the native video plane.
            let css = gtk::CssProvider::new();
            css.load_from_data("window.feedback-hole { background: transparent; }");
            gtk::style_context_add_provider_for_display(
                &WidgetExt::display(&window),
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_USER,
            );
            window.add_css_class("feedback-hole");
            window.present();
            crate::tests::settle_main_loop(20);

            let shot = capture_window(&window, Some(frame(16, 9))).unwrap();
            let mut pixels = vec![0; (shot.width() * shot.height() * 4) as usize];
            shot.download(&mut pixels, shot.width() as usize * 4);
            let centre = ((shot.height() / 2 * shot.width() + shot.width() / 2) * 4) as usize;
            assert_eq!(pixels[centre..centre + 4], [255, 0, 0, 255], "BGRA blue");

            // Noise does not compress: 24 MB of pixels, well over the report's 8 MiB.
            let mut seed = 1_u32;
            let noise: Vec<u8> = (0..3000 * 2000 * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8 | 1
                })
                .collect();
            let big: gdk::Texture = gdk::MemoryTexture::new(
                3000,
                2000,
                gdk::MemoryFormat::B8g8r8a8,
                &glib::Bytes::from_owned(noise),
                3000 * 4,
            )
            .upcast();
            assert!(Report::encode_screenshot(big.save_to_png_bytes().as_ref()).is_err());
            assert!(encode_attachment(&big, Some(&window)).is_ok());
            window.destroy();
        });
    }
}

//! Video X-Ray ("In Focus") overlay powered by `okp_core::jellyfin::focus` and `scenes`.
//!
//! Shows cast with lazy-loaded portraits, expandable actor filmography from the user's
//! Jellyfin library, chapters (clickable to seek), and live scene notes for verified films.

use super::*;
use serde_json::Value;

pub(crate) struct XRayOverlay {
    pub(crate) revealer: gtk::Revealer,
    title_label: gtk::Label,
    status_label: gtk::Label,
    scene_box: gtk::Box,
    cast_box: gtk::Box,
    chapters_box: gtk::Box,
    chapters_heading: gtk::Label,
    visible: Rc<Cell<bool>>,
    location: Rc<RefCell<Option<String>>>,
    verified_scenes: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
    state: Rc<RefCell<PlayerState>>,
    chrome: Rc<ChromeVisibility>,
    status_toast: Rc<StatusToast>,
    me: RefCell<std::rc::Weak<XRayOverlay>>,
}

impl XRayOverlay {
    pub(crate) fn new(
        state: Rc<RefCell<PlayerState>>,
        chrome: Rc<ChromeVisibility>,
        status_toast: Rc<StatusToast>,
    ) -> Rc<Self> {
        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
        revealer.set_transition_duration(160);
        revealer.set_reveal_child(false);
        revealer.set_can_target(false);
        revealer.set_halign(gtk::Align::End);
        revealer.set_valign(gtk::Align::Fill);
        revealer.set_margin_top(52);
        revealer.set_margin_bottom(96);
        revealer.set_margin_end(14);

        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("okp-xray-panel");
        card.set_size_request(340, -1);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("okp-xray-header");
        let badge = gtk::Label::new(Some("X-RAY"));
        badge.add_css_class("okp-xray-badge");
        header.append(&badge);
        let title_label = gtk::Label::new(Some("Cast & Scenes"));
        title_label.add_css_class("okp-xray-title");
        title_label.set_xalign(0.0);
        title_label.set_hexpand(true);
        title_label.set_ellipsize(pango::EllipsizeMode::End);
        header.append(&title_label);
        let close_btn = gtk::Button::from_icon_name("okp-window-close-symbolic");
        close_btn.add_css_class("okp-control-button");
        close_btn.add_css_class("okp-icon-button");
        close_btn.set_has_frame(false);
        close_btn.set_tooltip_text(Some("Close X-Ray (Ctrl+Shift+J)"));
        header.append(&close_btn);
        card.append(&header);

        let status_label = gtk::Label::new(None);
        status_label.add_css_class("okp-xray-status");
        status_label.set_xalign(0.0);
        status_label.set_wrap(true);
        status_label.set_visible(false);
        card.append(&status_label);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_bottom(12);

        let scene_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        scene_box.set_visible(false);
        body.append(&scene_box);

        let cast_heading = gtk::Label::new(Some("CAST"));
        cast_heading.add_css_class("okp-xray-section");
        cast_heading.set_xalign(0.0);
        body.append(&cast_heading);

        let cast_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.append(&cast_box);

        let chapters_heading = gtk::Label::new(Some("CHAPTERS"));
        chapters_heading.add_css_class("okp-xray-section");
        chapters_heading.set_xalign(0.0);
        chapters_heading.set_visible(false);
        body.append(&chapters_heading);

        let chapters_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        chapters_box.set_visible(false);
        body.append(&chapters_box);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_hexpand(true);
        scroller.set_vexpand(true);
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroller.set_child(Some(&body));
        card.append(&scroller);

        revealer.set_child(Some(&card));

        let overlay = Rc::new(Self {
            revealer,
            title_label,
            status_label,
            scene_box,
            cast_box,
            chapters_box,
            chapters_heading,
            visible: Rc::new(Cell::new(false)),
            location: Rc::new(RefCell::new(None)),
            verified_scenes: Rc::new(Cell::new(false)),
            generation: Rc::new(Cell::new(0)),
            state,
            chrome,
            status_toast,
            me: RefCell::new(std::rc::Weak::new()),
        });
        *overlay.me.borrow_mut() = Rc::downgrade(&overlay);

        let weak = Rc::downgrade(&overlay);
        close_btn.connect_clicked(move |_| {
            if let Some(me) = weak.upgrade() {
                me.hide();
            }
        });

        overlay
    }

    /// The panel belongs to the film: once the browse pages own the window it closes.
    pub(crate) fn close_when_shown(self: &Rc<Self>, browse: &gtk::Revealer) {
        let weak = Rc::downgrade(self);
        browse.connect_notify_local(Some("can-target"), move |revealer, _| {
            if revealer.can_target()
                && let Some(me) = weak.upgrade()
            {
                me.hide();
            }
        });
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.visible.get()
    }

    /// Whether the currently loaded media supports X-Ray (Jellyfin Direct Play stream).
    pub(crate) fn active_source(&self) -> Option<String> {
        let state = self.state.borrow();
        if let Some(url) = state.current_url.as_deref()
            && okp_core::jellyfin::is_direct_play(url)
        {
            return Some(url.to_owned());
        }
        None
    }

    pub(crate) fn toggle(&self) {
        if self.visible.get() {
            self.hide();
            return;
        }
        let Some(location) = self.active_source() else {
            self.status_toast
                .show("X-Ray is available during Jellyfin movie playback");
            return;
        };
        self.show_for(&location);
    }

    pub(crate) fn hide(&self) {
        if !self.visible.replace(false) {
            return;
        }
        self.revealer.set_reveal_child(false);
        self.revealer.set_can_target(false);
        self.chrome.unpin();
    }

    pub(crate) fn sync_source(&self, current_url: Option<&str>, position: Option<f64>) {
        let valid = current_url.is_some_and(okp_core::jellyfin::is_direct_play);
        if !valid {
            if self.visible.get() {
                self.hide();
            }
            self.location.borrow_mut().take();
            self.verified_scenes.set(false);
            return;
        }
        if self.visible.get()
            && self.location.borrow().as_deref() != current_url
            && let Some(url) = current_url
        {
            self.show_for(url);
            return;
        }
        if self.visible.get()
            && self.verified_scenes.get()
            && let Some(pos) = position
        {
            self.update_scene(pos);
        }
    }

    fn show_for(&self, location: &str) {
        let was_visible = self.visible.replace(true);
        if !was_visible {
            self.chrome.pin();
        }
        self.revealer.set_can_target(true);
        self.revealer.set_reveal_child(true);
        *self.location.borrow_mut() = Some(location.to_owned());
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);

        self.title_label.set_text("Loading X-Ray…");
        self.status_label.set_text("Fetching cast and scenes…");
        self.status_label.set_visible(true);
        clear_box(&self.scene_box);
        self.scene_box.set_visible(false);
        clear_box(&self.cast_box);
        clear_box(&self.chapters_box);
        self.chapters_heading.set_visible(false);
        self.chapters_box.set_visible(false);

        let loc = location.to_owned();
        let (tx, rx) = std::sync::mpsc::channel::<Option<Value>>();
        std::thread::spawn(move || {
            let _ = tx.send(okp_core::jellyfin::focus(&loc, None));
        });
        let weak = self.me.borrow().clone();
        let loc_check = location.to_owned();
        glib::timeout_add_local(Duration::from_millis(25), move || match rx.try_recv() {
            Ok(result) => {
                if let Some(me) = weak.upgrade()
                    && me.generation.get() == generation
                {
                    me.populate(&loc_check, result);
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn populate(&self, location: &str, data: Option<Value>) {
        let Some(data) = data else {
            self.title_label.set_text("X-Ray");
            self.status_label
                .set_text("Cast and scene details are unavailable for this title.");
            self.status_label.set_visible(true);
            return;
        };
        let title = data["title"].as_str().unwrap_or("X-Ray");
        self.title_label.set_text(title);
        self.status_label.set_visible(false);
        let verified = data["verifiedScenes"] == true;
        self.verified_scenes.set(verified);
        if verified {
            let pos = self
                .state
                .borrow()
                .mpv
                .as_ref()
                .and_then(|m| m.observed_playback_state().time_pos)
                .unwrap_or(0.0);
            self.update_scene(pos);
        }

        clear_box(&self.cast_box);
        let cast = data["cast"].as_array().cloned().unwrap_or_default();
        if cast.is_empty() {
            let empty = gtk::Label::new(Some("No cast listed on Jellyfin."));
            empty.add_css_class("okp-xray-status");
            empty.set_xalign(0.0);
            self.cast_box.append(&empty);
        } else {
            let generation = self.generation.get();
            for (idx, actor) in cast.iter().enumerate() {
                let name = actor["name"].as_str().unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let role = actor["role"].as_str().unwrap_or("").trim();
                let item_box = gtk::Box::new(gtk::Orientation::Vertical, 4);

                let row_btn = gtk::Button::new();
                row_btn.add_css_class("okp-xray-actor-row");
                row_btn.set_has_frame(false);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let avatar = gtk::Picture::new();
                avatar.add_css_class("okp-xray-avatar");
                avatar.set_size_request(40, 40);
                avatar.set_content_fit(gtk::ContentFit::Cover);
                avatar.set_can_shrink(true);
                row.append(&avatar);

                let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
                text.set_hexpand(true);
                text.set_valign(gtk::Align::Center);
                let name_lbl = gtk::Label::new(Some(name));
                name_lbl.add_css_class("okp-xray-actor-name");
                name_lbl.set_xalign(0.0);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                text.append(&name_lbl);
                if !role.is_empty() {
                    let role_lbl = gtk::Label::new(Some(role));
                    role_lbl.add_css_class("okp-xray-actor-role");
                    role_lbl.set_xalign(0.0);
                    role_lbl.set_ellipsize(pango::EllipsizeMode::End);
                    text.append(&role_lbl);
                }
                row.append(&text);
                row_btn.set_child(Some(&row));
                item_box.append(&row_btn);

                let credits_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
                credits_box.add_css_class("okp-xray-credits");
                credits_box.set_visible(false);
                item_box.append(&credits_box);

                // Click an actor to load their other movies in the library.
                let loaded_credits = Rc::new(Cell::new(false));
                let loc_for_click = location.to_owned();
                let credits_target = credits_box.clone();
                row_btn.connect_clicked(move |_| {
                    if credits_target.is_visible() {
                        credits_target.set_visible(false);
                        return;
                    }
                    credits_target.set_visible(true);
                    if loaded_credits.replace(true) {
                        return;
                    }
                    clear_box(&credits_target);
                    let loading = gtk::Label::new(Some("Checking library…"));
                    loading.add_css_class("okp-xray-actor-role");
                    loading.set_xalign(0.0);
                    credits_target.append(&loading);
                    let loc = loc_for_click.clone();
                    let (tx, rx) = std::sync::mpsc::channel::<Option<Value>>();
                    std::thread::spawn(move || {
                        let mut reply = okp_core::jellyfin::focus(&loc, Some(idx));
                        for delay in [250, 500, 1000] {
                            if !reply.as_ref().is_some_and(|v| v["foldersLoading"] == true) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(delay));
                            reply = okp_core::jellyfin::focus(&loc, Some(idx));
                        }
                        let _ = tx.send(reply);
                    });
                    let target = credits_target.clone();
                    let loaded_credits = loaded_credits.clone();
                    glib::timeout_add_local(Duration::from_millis(30), move || {
                        match rx.try_recv() {
                            Ok(reply) => {
                                if reply.as_ref().is_some_and(|v| v["foldersLoading"] == true) {
                                    loading.set_label(
                                        "Jellyfin folders are still loading. Reopen to try again.",
                                    );
                                    loaded_credits.set(false);
                                    return glib::ControlFlow::Break;
                                }
                                clear_box(&target);
                                let movies = reply
                                    .as_ref()
                                    .and_then(|v| v["otherMovies"].as_array())
                                    .cloned()
                                    .unwrap_or_default();
                                if movies.is_empty() {
                                    let lbl =
                                        gtk::Label::new(Some("No other films in your library."));
                                    lbl.add_css_class("okp-xray-actor-role");
                                    lbl.set_xalign(0.0);
                                    target.append(&lbl);
                                } else {
                                    let hdr = gtk::Label::new(Some("Also in your library:"));
                                    hdr.add_css_class("okp-xray-actor-role");
                                    hdr.set_xalign(0.0);
                                    target.append(&hdr);
                                    for m in movies.iter().take(6) {
                                        let t = m["title"].as_str().unwrap_or("");
                                        let line = match m["year"].as_i64() {
                                            Some(y) => format!("• {t} ({y})"),
                                            None => format!("• {t}"),
                                        };
                                        let lbl = gtk::Label::new(Some(&line));
                                        lbl.add_css_class("okp-xray-credit-item");
                                        lbl.set_xalign(0.0);
                                        lbl.set_ellipsize(pango::EllipsizeMode::End);
                                        target.append(&lbl);
                                    }
                                }
                                glib::ControlFlow::Break
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => {
                                glib::ControlFlow::Continue
                            }
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                glib::ControlFlow::Break
                            }
                        }
                    });
                });

                // Lazy-load actor portrait off the main thread.
                let loc_for_portrait = location.to_owned();
                let (ptx, prx) = std::sync::mpsc::channel::<Option<String>>();
                std::thread::spawn(move || {
                    let _ = ptx.send(okp_core::jellyfin::focus_portrait(&loc_for_portrait, idx));
                });
                let avatar_weak = avatar.downgrade();
                let gen_ref = Rc::clone(&self.generation);
                glib::timeout_add_local(Duration::from_millis(40), move || match prx.try_recv() {
                    Ok(Some(encoded)) => {
                        if gen_ref.get() == generation
                            && let Some(pic) = avatar_weak.upgrade()
                        {
                            let bytes = glib::base64_decode(&encoded);
                            if let Ok(tex) =
                                gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
                            {
                                pic.set_paintable(Some(&tex));
                            }
                        }
                        glib::ControlFlow::Break
                    }
                    Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                });

                self.cast_box.append(&item_box);
            }
        }

        clear_box(&self.chapters_box);
        let chapters = data["chapters"].as_array().cloned().unwrap_or_default();
        if !chapters.is_empty() {
            self.chapters_heading.set_visible(true);
            self.chapters_box.set_visible(true);
            for ch in chapters.iter().take(40) {
                let name = ch["name"].as_str().unwrap_or("Chapter");
                let start = ch["startSeconds"].as_f64().unwrap_or(0.0);
                let btn = gtk::Button::new();
                btn.add_css_class("okp-xray-chapter-row");
                btn.set_has_frame(false);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let time = gtk::Label::new(Some(&okp_core::music_library::format_clock(start)));
                time.add_css_class("okp-xray-actor-role");
                row.append(&time);
                let lbl = gtk::Label::new(Some(name));
                lbl.add_css_class("okp-xray-credit-item");
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                row.append(&lbl);
                btn.set_child(Some(&row));
                let st = Rc::clone(&self.state);
                btn.connect_clicked(move |_| {
                    if let Some(mpv) = st.borrow().mpv.as_ref() {
                        let _ = mpv.seek_absolute(start);
                    }
                });
                self.chapters_box.append(&btn);
            }
        }
    }

    fn update_scene(&self, seconds: f64) {
        clear_box(&self.scene_box);
        let Some(scene) = okp_core::jellyfin::scene_at(seconds, true) else {
            self.scene_box.set_visible(false);
            return;
        };
        let hdr = gtk::Label::new(Some("IN THIS SCENE"));
        hdr.add_css_class("okp-xray-section");
        hdr.set_xalign(0.0);
        self.scene_box.append(&hdr);
        if let Some(visible) = scene["visible"].as_array() {
            for who in visible.iter().filter_map(Value::as_str) {
                let lbl = gtk::Label::new(Some(who));
                lbl.add_css_class("okp-xray-actor-name");
                lbl.set_xalign(0.0);
                self.scene_box.append(&lbl);
            }
        }
        if let Some(music) = scene["music"].as_str() {
            let lbl = gtk::Label::new(Some(&format!("Music: {music}")));
            lbl.add_css_class("okp-xray-credit-item");
            lbl.set_xalign(0.0);
            lbl.set_wrap(true);
            self.scene_box.append(&lbl);
        }
        if let Some(fact) = scene["fact"].as_str() {
            let lbl = gtk::Label::new(Some(fact));
            lbl.add_css_class("okp-xray-credit-item");
            lbl.set_xalign(0.0);
            lbl.set_wrap(true);
            self.scene_box.append(&lbl);
        }
        self.scene_box.set_visible(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn leaving_the_film_for_the_browse_pages_closes_the_panel() {
        crate::tests::on_gtk_thread(|| {
            let xray = XRayOverlay::new(
                Rc::new(RefCell::new(PlayerState::default())),
                Rc::new(ChromeVisibility::new()),
                Rc::new(StatusToast::new()),
            );
            let browse = gtk::Revealer::new();
            browse.set_can_target(false);
            xray.close_when_shown(&browse);

            xray.show_for("http://127.0.0.1:9/Items/film/stream");
            assert!(xray.is_visible() && xray.revealer.reveals_child());

            browse.set_can_target(true);
            assert!(!xray.is_visible());
            assert!(!xray.revealer.reveals_child());
            assert_eq!(xray.chrome.pin_count.get(), 0, "the chrome may hide again");
        });
    }
}

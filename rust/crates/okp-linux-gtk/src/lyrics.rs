use super::*;

/// The audio lyrics surface: an Apple-Music-style overlay that fills the (video-less) plane while an
/// audio file plays. The shared [`SessionLyrics`] coordinator (okp-session) finds and parses the
/// sidecar `.lrc` (or a cached LRCLIB sheet) off this thread, drops stale results on a track switch,
/// and projects the [`LyricsLookupView`] this surface renders — the active line brightened, the rest
/// dimmed. Synced sheets scroll the active line toward centre and each line seeks on click; a plain
/// (untimed) sheet reads as a static scroll; otherwise the session's status message and detail show,
/// with the online lookup the session offers: Look up online (Try again after a miss or a failure),
/// and Cancel while a lookup runs. Only that explicit button contacts LRCLIB, as on macOS.
///
/// It is audio-only by design: [`current_audio_path`] gates on [`media_formats::is_audio`], so a
/// video file never reveals it and the video-first player stays untouched. The rules live in the
/// session; this module is UI and orchestration only.
pub(crate) struct LyricsSurface {
    revealer: gtk::Revealer,
    header: gtk::Label,
    origin: gtk::Label,
    scroller: gtk::ScrolledWindow,
    list: gtk::Box,
    state: LyricsRenderState,
}

/// Cached render state so the 200 ms poll rebuilds the row widgets only when the projected sheet
/// changes and otherwise just moves the highlight. `rows` is aligned 1:1 with the view's lines for a
/// synced sheet (the widget each `is-active` toggle lands on); it is empty for plain lyrics and the
/// empty state, where there is no per-line highlight to drive.
struct LyricsRenderState {
    /// Shared with the lookup and cancel buttons, which dispatch to it.
    coordinator: Rc<RefCell<SessionLyrics>>,
    /// The last rendered view without its active line, so a highlight move rebuilds nothing.
    rendered: RefCell<Option<LyricsLookupView>>,
    rows: RefCell<Vec<gtk::Widget>>,
    active: Cell<Option<usize>>,
    // The visual smoke hook (`OKP_OPEN_LYRICS_ON_STARTUP`) freezes the poll on fixture lyrics; the
    // freeze releases the moment real audio media loads, so an inherited env var can never pin the
    // fixture over a real session.
    preview_frozen: Cell<bool>,
}

impl LyricsRenderState {
    fn new(lrclib_base_url: Option<String>) -> Self {
        Self {
            // The surface polls on its own tick, so finished loads need no wake-up. Fetched
            // sheets are cached under `$XDG_CACHE_HOME/ok-player/lyrics`; the LRCLIB address
            // is the settings' `lyrics.lrclib_base_url`, or lrclib.net.
            coordinator: Rc::new(RefCell::new(SessionLyrics::new(
                Arc::new(|| {}),
                Some(app_cache_dir()),
                lrclib_base_url,
            ))),
            rendered: RefCell::new(None),
            rows: RefCell::new(Vec::new()),
            active: Cell::new(None),
            preview_frozen: Cell::new(false),
        }
    }
}

/// Which fixture the visual smoke hook renders (`OKP_OPEN_LYRICS_ON_STARTUP`): a synced sheet with a
/// live highlight, a plain (untimed) sheet, or the empty state.
#[derive(Clone, Copy)]
pub(crate) enum LyricsPreviewMode {
    Synced,
    Plain,
    Empty,
}

const LYRICS_PREVIEW_PLAIN: &str = "Wander down the boulevard\n\
    Counting every falling star\n\
    Nothing here but you and me\n\
    And the hum of the city, endlessly";

/// Build the surface. `lrclib_base_url` is the configured LRCLIB address (`None`: lrclib.net).
pub(crate) fn build_lyrics_surface(lrclib_base_url: Option<String>) -> LyricsSurface {
    let header = gtk::Label::new(Some("LYRICS"));
    header.add_css_class("okp-lyrics-header");

    // Where a fetched sheet came from (LRCLIB, or the cache of an earlier lookup).
    let origin = gtk::Label::new(None);
    origin.add_css_class("okp-lyrics-origin");
    origin.set_valign(gtk::Align::Center);
    origin.set_visible(false);

    let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header_row.set_halign(gtk::Align::Center);
    header_row.append(&header);
    header_row.append(&origin);

    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.add_css_class("okp-lyrics-list");
    list.set_halign(gtk::Align::Center);
    list.set_valign(gtk::Align::Start);

    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("okp-lyrics-scroller");
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_child(Some(&list));

    // The scrim background lives on the revealer itself (the proven empty-surface pattern) so it
    // fills the whole plane; the content column is centred and capped inside it.
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.add_css_class("okp-lyrics-content");
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Fill);
    content.append(&header_row);
    content.append(&scroller);

    let revealer = gtk::Revealer::new();
    revealer.add_css_class("okp-lyrics-surface");
    revealer.set_halign(gtk::Align::Fill);
    revealer.set_valign(gtk::Align::Fill);
    revealer.set_transition_duration(180);
    revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
    revealer.set_reveal_child(false);
    revealer.set_can_target(false);
    // The scrim background lives on the revealer, so a collapsed child alone is not
    // enough: the full-size overlay would still paint over video and the welcome canvas.
    revealer.set_visible(false);
    revealer.set_child(Some(&content));

    LyricsSurface {
        revealer,
        header,
        origin,
        scroller,
        list,
        state: LyricsRenderState::new(lrclib_base_url),
    }
}

impl LyricsSurface {
    pub(crate) fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    /// True while the visual smoke hook is pinning a fixture sheet. The poll uses this to keep the
    /// welcome surface hidden underneath the preview (in production the welcome surface is already
    /// hidden by loaded media, so this is always false there).
    pub(crate) fn is_preview_frozen(&self) -> bool {
        self.state.preview_frozen.get()
    }

    /// Reconcile the surface against the current media: report it to the session coordinator,
    /// hide the surface for video / no media, reveal it for audio, (re)build the sheet when the
    /// projected view changes, and move the highlight to the current position.
    pub(crate) fn update(&self, state: &Rc<RefCell<PlayerState>>) {
        if self.state.preview_frozen.get() {
            if current_audio_path(state).is_some() {
                self.state.preview_frozen.set(false);
            } else {
                return;
            }
        }

        let path = current_audio_path(state);
        let (metadata, duration, private_session) = {
            let state = state.borrow();
            let playback = state.mpv.as_ref().map(|mpv| mpv.observed_playback_state());
            let tags = state
                .mpv
                .as_ref()
                .and_then(|mpv| mpv.observed_audio_metadata());
            (
                // An audio file shows its sheet before (or without) tags.
                AudioMetadata {
                    title: tags.as_ref().and_then(|tags| tags.title.clone()),
                    artist: tags.as_ref().and_then(|tags| tags.artist.clone()),
                    album: tags.as_ref().and_then(|tags| tags.album.clone()),
                },
                playback.and_then(|playback| playback.duration),
                state.private_session,
            )
        };
        let source = path.as_deref().map(MediaSource::local);
        let view = {
            let mut coordinator = self.state.coordinator.borrow_mut();
            coordinator.poll();
            coordinator.observe(
                source.as_ref(),
                source.as_ref().map(|_| &metadata),
                duration,
                private_session,
            );
            coordinator.lookup_view(Some(observed_position(state)))
        };

        if source.is_none() {
            self.hide();
            return;
        }

        self.reveal();
        self.render(view, state);
    }

    fn reveal(&self) {
        self.revealer.set_visible(true);
        self.revealer.set_reveal_child(true);
        self.revealer.set_can_target(true);
    }

    fn hide(&self) {
        self.revealer.set_reveal_child(false);
        self.revealer.set_can_target(false);
        self.revealer.set_visible(false);
        if self.state.rendered.borrow().is_none() {
            return;
        }
        self.state.rendered.replace(None);
        clear_list_box_children(&self.list);
        self.state.rows.borrow_mut().clear();
        self.state.active.set(None);
    }

    /// Render `view`: rebuild the rows only when the sheet itself changed, then move the
    /// highlight to its active line.
    fn render(&self, view: LyricsLookupView, state: &Rc<RefCell<PlayerState>>) {
        let active = view.active_index;
        let sheet = LyricsLookupView {
            active_index: None,
            ..view
        };
        if self.state.rendered.borrow().as_ref() != Some(&sheet) {
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
                && let Ok(json) = serde_json::to_string(&sheet)
            {
                // What the surface renders, exactly as okp-session projected it, for Xvfb smokes.
                eprintln!("interaction: lyrics-view={json}");
            }
            self.rebuild(&sheet, state);
            self.state.rendered.replace(Some(sheet));
        }
        self.update_highlight(active);
    }

    /// Replace the rendered sheet from the projected view. Clears the old rows, resets the
    /// highlight, and picks the header/body for the synced / plain / status case.
    fn rebuild(&self, view: &LyricsLookupView, state: &Rc<RefCell<PlayerState>>) {
        clear_list_box_children(&self.list);
        self.state.rows.borrow_mut().clear();
        self.state.active.set(None);
        self.header.set_text(&view.header);
        let origin = lyrics_origin_badge(view);
        self.origin.set_text(origin.unwrap_or_default());
        self.origin.set_visible(origin.is_some());

        if !matches!(
            view.state,
            LyricsLookupState::Synced | LyricsLookupState::Plain
        ) {
            self.list.set_valign(gtk::Align::Center);
            self.list
                .append(&lyrics_status_row(view, &self.state.coordinator));
            return;
        }

        self.list.set_valign(gtk::Align::Start);
        if view.state == LyricsLookupState::Synced {
            let mut rows = Vec::with_capacity(view.lines.len());
            for line in &view.lines {
                let row = synced_lyric_row(line, state);
                self.list.append(&row);
                rows.push(row);
            }
            self.state.rows.replace(rows);
        } else {
            for line in &view.lines {
                self.list.append(&plain_lyric_row(&line.text));
            }
        }
    }

    /// Move the active-line highlight to `index` (synced sheets only). No-op for plain lyrics and
    /// the empty state, which carry no per-line highlight.
    fn update_highlight(&self, index: Option<usize>) {
        if index == self.state.active.get() {
            return;
        }

        let rows = self.state.rows.borrow();
        if let Some(previous) = self.state.active.get().and_then(|i| rows.get(i)) {
            previous.remove_css_class("is-active");
        }
        self.state.active.set(index);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
            && let Some(index) = index
        {
            eprintln!("interaction: lyrics-active={index}");
        }
        if let Some(active) = index.and_then(|i| rows.get(i)) {
            active.add_css_class("is-active");
            scroll_row_into_view(&self.scroller, &self.list, active);
        }
    }

    /// Visual smoke hook: freeze the poll and render a fixture sheet so the surface can be
    /// screenshot-tested without loaded media. Presentational only; production never calls this.
    pub(crate) fn open_preview(&self, state: &Rc<RefCell<PlayerState>>, mode: LyricsPreviewMode) {
        self.state.preview_frozen.set(true);
        self.reveal();
        self.render(preview_lookup_view(lyrics_preview_view(mode)), state);
    }
}

/// The fixture view the visual smoke hook renders, projected through the session like a real sheet.
pub(crate) fn lyrics_preview_view(mode: LyricsPreviewMode) -> LyricsView {
    let (document, position) = match mode {
        LyricsPreviewMode::Synced => lyrics_preview_sample(),
        LyricsPreviewMode::Plain => (lrc::parse(Some(LYRICS_PREVIEW_PLAIN)), 0.0),
        LyricsPreviewMode::Empty => (lrc::LrcDocument::default(), 0.0),
    };
    project_local_lyrics(
        None,
        0,
        &okp_core::lyrics::LocalLyrics::from_document(document),
        Some(position),
    )
}

/// A fixture sheet as the lookup view the surface renders: local lyrics, nothing online.
fn preview_lookup_view(view: LyricsView) -> LyricsLookupView {
    let state = match view.state {
        LyricsState::Unavailable => LyricsLookupState::Unavailable,
        LyricsState::Loading => LyricsLookupState::Loading,
        LyricsState::Synced => LyricsLookupState::Synced,
        LyricsState::Plain => LyricsLookupState::Plain,
        LyricsState::Missing => LyricsLookupState::Missing,
        LyricsState::Invalid => LyricsLookupState::Invalid,
    };
    LyricsLookupView {
        source: view.source,
        generation: view.generation,
        header: view.header,
        state,
        origin: LyricsSourceKind::None,
        message: view.message,
        detail: None,
        lines: view.lines,
        active_index: view.active_index,
        lookup_in_flight: false,
        can_lookup_online: false,
        private_session: false,
    }
}

/// The badge beside the header for a sheet that came from LRCLIB or its cache, as on macOS.
pub(crate) fn lyrics_origin_badge(view: &LyricsLookupView) -> Option<&'static str> {
    if !matches!(
        view.state,
        LyricsLookupState::Synced | LyricsLookupState::Plain | LyricsLookupState::Instrumental
    ) {
        return None;
    }
    match view.origin {
        LyricsSourceKind::Cache => Some("CACHED"),
        LyricsSourceKind::LrclibExact | LyricsSourceKind::LrclibSearch => Some("LRCLIB"),
        LyricsSourceKind::Karaoke => Some("KARAOKE"),
        LyricsSourceKind::Sidecar | LyricsSourceKind::None => None,
    }
}

/// The local audio path whose lyrics should show, or `None` for video / a stream / no media. The
/// extension gate keeps the surface off the video-first player entirely, mirroring the Windows
/// `MediaFormats.IsAudio` half of its audio-surface gate.
pub(crate) fn current_audio_path(state: &Rc<RefCell<PlayerState>>) -> Option<PathBuf> {
    let state = state.borrow();
    let path = state.current_file.as_ref()?;
    media_formats::is_audio(path).then(|| path.clone())
}

fn observed_position(state: &Rc<RefCell<PlayerState>>) -> f64 {
    state
        .borrow()
        .mpv
        .as_ref()
        .and_then(|mpv| mpv.observed_playback_state().time_pos)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
}

/// One synced line: a flat button so a click seeks to its timestamp (Apple-Music-style tap-to-jump).
/// An empty line is a carried instrumental gap — render a quiet rest glyph rather than a blank,
/// clickable-looking row.
fn synced_lyric_row(line: &LyricsLineView, state: &Rc<RefCell<PlayerState>>) -> gtk::Widget {
    let label = gtk::Label::new(Some(&line.text));
    label.set_wrap(true);
    label.set_justify(gtk::Justification::Center);
    label.set_max_width_chars(48);

    let button = gtk::Button::new();
    button.add_css_class("okp-lyrics-line");
    if line.is_gap {
        button.add_css_class("is-gap");
    }
    button.set_has_frame(false);
    button.set_child(Some(&label));

    let time = line.time_seconds;
    let seek_state = Rc::clone(state);
    button.connect_clicked(move |_| {
        seek_to_time(&seek_state, time);
    });
    button.upcast()
}

fn plain_lyric_row(text: &str) -> gtk::Widget {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-lyrics-line-plain");
    label.set_wrap(true);
    label.set_justify(gtk::Justification::Center);
    label.set_max_width_chars(48);
    label.set_halign(gtk::Align::Center);
    label.upcast()
}

/// Everything but a sheet: the session's message and detail under an icon (a spinner while
/// loading), and the online lookup the view offers. Look up online reads Try again after a miss
/// on LRCLIB or a failed lookup, as on macOS; Cancel shows while a lookup runs. The buttons
/// dispatch to the session coordinator; the next poll renders what it answers.
fn lyrics_status_row(
    view: &LyricsLookupView,
    coordinator: &Rc<RefCell<SessionLyrics>>,
) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
    row.add_css_class("okp-lyrics-empty");
    row.set_halign(gtk::Align::Center);
    row.set_valign(gtk::Align::Center);

    if view.state == LyricsLookupState::Loading {
        let spinner = gtk::Spinner::new();
        spinner.add_css_class("okp-lyrics-empty-icon");
        spinner.set_size_request(30, 30);
        spinner.set_halign(gtk::Align::Center);
        spinner.start();
        row.append(&spinner);
    } else {
        let icon_name = match view.state {
            LyricsLookupState::Invalid | LyricsLookupState::Error => "okp-dialog-warning-symbolic",
            LyricsLookupState::NotFound => "okp-system-search-symbolic",
            _ => "okp-audio-x-generic-symbolic",
        };
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.add_css_class("okp-lyrics-empty-icon");
        icon.set_pixel_size(30);
        row.append(&icon);
    }

    if let Some(message) = view.message.as_deref() {
        let label = gtk::Label::new(Some(message));
        label.add_css_class("okp-lyrics-empty-text");
        label.set_justify(gtk::Justification::Center);
        label.set_wrap(true);
        label.set_max_width_chars(36);
        row.append(&label);
    }
    if let Some(detail) = view.detail.as_deref().filter(|detail| !detail.is_empty()) {
        let label = gtk::Label::new(Some(detail));
        label.add_css_class("okp-lyrics-empty-detail");
        label.set_justify(gtk::Justification::Center);
        label.set_wrap(true);
        label.set_max_width_chars(44);
        row.append(&label);
    }

    let action = if view.state == LyricsLookupState::Loading && view.lookup_in_flight {
        Some(("Cancel", LyricsAction::Cancel {}, "is-secondary"))
    } else if view.can_lookup_online {
        let label = if matches!(
            view.state,
            LyricsLookupState::NotFound | LyricsLookupState::Error
        ) {
            "Try again"
        } else {
            "Look up online"
        };
        Some((label, LyricsAction::Lookup {}, "is-primary"))
    } else {
        None
    };
    if let Some((label, action, emphasis)) = action {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: lyrics-action-button={label}");
        }
        let button = gtk::Button::with_label(label);
        button.add_css_class("okp-lyrics-action");
        button.add_css_class(emphasis);
        button.set_halign(gtk::Align::Center);
        let coordinator = Rc::clone(coordinator);
        button.connect_clicked(move |_| {
            let (reply, _) = coordinator.borrow_mut().dispatch(&action);
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                let name = match action {
                    LyricsAction::Lookup {} => "lookup",
                    LyricsAction::Cancel {} => "cancel",
                    LyricsAction::Configure { .. } => "configure",
                };
                let reply = serde_json::to_string(&reply).unwrap_or_default();
                eprintln!("interaction: lyrics-action={name} reply={reply}");
            }
        });
        row.append(&button);
    }

    row.upcast()
}

fn clear_list_box_children(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// Scroll the active row toward the vertical centre of the viewport. Defensive: if the row has no
/// resolved bounds yet (a poll tick before the first layout), the highlight still lands and the
/// scroll settles on the next tick.
fn scroll_row_into_view(scroller: &gtk::ScrolledWindow, list: &gtk::Box, row: &gtk::Widget) {
    let Some(bounds) = row.compute_bounds(list) else {
        return;
    };
    let adjustment = scroller.vadjustment();
    let row_center = f64::from(bounds.y()) + f64::from(bounds.height()) / 2.0;
    let target = row_center - adjustment.page_size() / 2.0;
    let ceiling = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
    adjustment.set_value(target.clamp(adjustment.lower(), ceiling));
}

/// Representative synced lyrics for the visual smoke hook. Built through the real core parser so the
/// fixture exercises the same path production does. The position lands on a mid-sheet line so the
/// active-line brightening is captured. Fixture only — the live surface always renders from a
/// discovered sidecar.
pub(crate) fn lyrics_preview_sample() -> (lrc::LrcDocument, f64) {
    let sheet = "[ti:Neon Skyline]\n\
        [ar:The Wander Club]\n\
        [00:00.00]City lights blur into the rain\n\
        [00:05.40]Every window holds a name\n\
        [00:11.20]We were chasing something bright\n\
        [00:16.80]A neon skyline out of sight\n\
        [00:22.50]So hold the night a little longer\n\
        [00:28.30]Every heartbeat pulling stronger\n\
        [00:34.10]Down the avenue we go\n\
        [00:39.90]Where the quiet rivers flow\n";
    (lrc::parse(Some(sheet)), 17.5)
}

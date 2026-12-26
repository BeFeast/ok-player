use super::*;

use okp_core::karaoke::{DUET_VOCAL_LEVEL, KaraokeTokenEdit, MAX_VOCAL_LEVEL, SOLO_VOCAL_LEVEL};
use okp_core::lrc;
use okp_session::karaoke::{
    EngineStep, KaraokeAction, KaraokeConnectionState, KaraokeMode, KaraokeServiceView,
    KaraokeState, KaraokeView, SessionKaraoke, apply_mpv_step,
};
use okp_session::protocol::DispatchResult;

/// Quick practice speed presets offered in the Stage view.
pub(crate) const STAGE_SPEED_PRESETS: [f64; 4] = [0.75, 0.85, 1.0, 1.15];

/// Vocal mix presets for Karaoke mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KaraokePreset {
    /// Pure instrumental (0% guide vocals).
    Solo,
    /// Instrumental with audible guide vocals (35%).
    Duet,
}

impl KaraokePreset {
    #[must_use]
    pub(crate) const fn vocal_level(self) -> u8 {
        match self {
            Self::Solo => SOLO_VOCAL_LEVEL,
            Self::Duet => DUET_VOCAL_LEVEL,
        }
    }
}

/// Session-owned Karaoke coordinator embedded in [`PlayerState`].
pub(crate) struct ShellKaraoke {
    session: SessionKaraoke,
    /// When the engine reports `AudioGraphFailed`, keep track so we forward it once.
    pending_graph_error: Option<String>,
}

impl Default for ShellKaraoke {
    fn default() -> Self {
        Self::new(Some(thumbnails::cache_base()), None, None, 0)
    }
}

impl ShellKaraoke {
    pub(crate) fn new(
        cache_dir: Option<PathBuf>,
        service_url: Option<String>,
        token: Option<String>,
        vocal_level: u8,
    ) -> Self {
        Self {
            session: SessionKaraoke::new(
                Arc::new(|| {}),
                cache_dir,
                service_url,
                token,
                vocal_level,
            ),
            pending_graph_error: None,
        }
    }

    pub(crate) fn from_settings(settings: &settings::SettingsStore) -> Self {
        Self::new(
            Some(thumbnails::cache_base()),
            settings.karaoke_service_url(),
            settings.karaoke_service_token(),
            settings.karaoke_vocal_level(),
        )
    }

    /// The window closes: a job that runs is cancelled and tells its service, for no longer than
    /// `grace`. `None` when there is nothing to tell.
    pub(crate) fn shutdown_detached(
        &mut self,
        grace: Duration,
    ) -> Option<std::thread::JoinHandle<()>> {
        self.session.shutdown_detached()?.wait_aside(grace)
    }

    pub(crate) fn begin_source(&mut self) -> bool {
        self.pending_graph_error = None;
        self.session.begin_source()
    }

    pub(crate) fn set_private(&mut self, private_session: bool) -> bool {
        self.session.set_private(private_session)
    }

    pub(crate) fn record_graph_failure(&mut self, message: String) {
        self.pending_graph_error = Some(message);
    }

    pub(crate) fn observe(
        &mut self,
        source: Option<&MediaSource>,
        audio_file: bool,
        title: Option<&str>,
        private_session: bool,
    ) -> bool {
        self.session
            .observe(source, audio_file, title, private_session)
    }

    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = self.session.poll();
        if let Some(message) = self.pending_graph_error.take()
            && self.session.graph_failed(&message)
        {
            changed = true;
        }
        changed
    }

    pub(crate) fn dispatch(&mut self, action: &KaraokeAction) -> (DispatchResult, bool) {
        self.session.dispatch(action)
    }

    pub(crate) fn take_lyrics(
        &mut self,
    ) -> Option<(
        Option<MediaSource>,
        Option<okp_core::lrclib::ResolvedLyrics>,
    )> {
        self.session.take_lyrics()
    }

    pub(crate) fn plan(&mut self, tracks: &[okp_mpv::Track]) -> Option<EngineStep> {
        self.session.plan(tracks)
    }

    #[must_use]
    pub(crate) fn view(&self) -> KaraokeView {
        self.session.view()
    }

    #[must_use]
    pub(crate) fn service_view(&self) -> KaraokeServiceView {
        self.session.service_view()
    }
}

/// Apply any pending Karaoke engine step (adding stems, switching audio tracks, or setting the
/// vocal blend `lavfi-complex` graph) against the live mpv player without reloading the file.
pub(crate) fn sync_karaoke_engine(state: &Rc<RefCell<PlayerState>>) {
    let tracks = {
        let state = state.borrow();
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        mpv.observed_tracks()
    };
    let step = state.borrow_mut().karaoke.plan(&tracks);
    let Some(step) = step else {
        return;
    };
    let result = {
        let state = state.borrow();
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        apply_mpv_step(mpv, &step)
    };
    if let Err(error) = result {
        eprintln!("Karaoke engine step failed: {error}");
    }
}

/// Persist the global vocal blend level to `settings.json` and dispatch it to `SessionKaraoke`.
pub(crate) fn set_karaoke_vocal_level(state: &Rc<RefCell<PlayerState>>, level: u8) {
    let clamped = level.min(MAX_VOCAL_LEVEL);
    let (reply, _) = state
        .borrow_mut()
        .karaoke
        .dispatch(&KaraokeAction::SetVocalLevel { level: clamped });
    if matches!(reply, DispatchResult::Rejected { .. }) {
        return;
    }
    {
        let mut st = state.borrow_mut();
        st.settings.set_karaoke_vocal_level(clamped);
        save_settings_soon(&mut st, false);
    }
    sync_karaoke_engine(state);
}

/// Apply a Solo or Duet preset: ensures Karaoke (Instrumental) mode and sets the preset's vocal
/// blend level (persisted to settings).
pub(crate) fn apply_karaoke_preset(state: &Rc<RefCell<PlayerState>>, preset: KaraokePreset) {
    let view = state.borrow().karaoke.view();
    if view.state != KaraokeState::Ready {
        return;
    }
    if preset == KaraokePreset::Duet && (!view.has_vocals || view.blend_note.is_some()) {
        return;
    }
    if view.mode != KaraokeMode::Instrumental {
        let _ = state
            .borrow_mut()
            .karaoke
            .dispatch(&KaraokeAction::SetMode {
                mode: KaraokeMode::Instrumental,
            });
    }
    set_karaoke_vocal_level(state, preset.vocal_level());
}

/// Save the Karaoke service URL and token edit to `settings.json` and update the live session.
pub(crate) fn save_karaoke_service(
    state: &Rc<RefCell<PlayerState>>,
    service_url: &str,
    token: KaraokeTokenEdit,
) -> Result<(), String> {
    let mut st = state.borrow_mut();
    st.settings
        .ensure_karaoke_service_seen()
        .map_err(|error| error.to_string())?;
    let path = st.settings.path_for_edit();
    okp_core::settings_store::SettingsStore::edit_karaoke_service_at(path, service_url, &token)
        .map_err(|error| error.to_string())?;
    // Read again, not replaced: it may have changes that could not be written until now.
    st.settings.refresh().map_err(|error| error.to_string())?;
    let (reply, _) = st.karaoke.dispatch(&KaraokeAction::SaveService {
        service_url: service_url.to_owned(),
        token,
    });
    match reply {
        DispatchResult::Rejected { message, .. } => Err(message),
        _ => Ok(()),
    }
}

/// Projection of what the Stage view renders at a given playback position.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StageProjection {
    pub(crate) has_synced_lyrics: bool,
    pub(crate) active_line_index: Option<usize>,
    pub(crate) current_line_text: String,
    pub(crate) current_line_markup: String,
    pub(crate) used_word_timing: bool,
    pub(crate) active_word_index: Option<usize>,
    pub(crate) next_line_text: Option<String>,
    pub(crate) two_line_loop_bounds: Option<(f64, f64)>,
}

/// Project the current & next Stage lines, active-word Pango markup (with line-level fallback),
/// and two-line practice loop bounds from a [`LyricsLookupView`].
#[must_use]
pub(crate) fn project_stage(
    view: &LyricsLookupView,
    position_seconds: f64,
    duration_seconds: Option<f64>,
) -> StageProjection {
    if view.state != LyricsLookupState::Synced || view.lines.is_empty() {
        let fallback = if view.state == LyricsLookupState::Plain {
            "Plain lyrics have no timestamps · instrumental playback continues"
        } else {
            "No synced lyrics for Stage view · instrumental playback continues"
        };
        return StageProjection {
            has_synced_lyrics: false,
            active_line_index: None,
            current_line_text: fallback.to_owned(),
            current_line_markup: glib::markup_escape_text(fallback).to_string(),
            used_word_timing: false,
            active_word_index: None,
            next_line_text: None,
            two_line_loop_bounds: None,
        };
    }

    let lrc_lines: Vec<lrc::LrcLine> = view
        .lines
        .iter()
        .map(|line| {
            lrc::LrcLine::from_words(
                line.time_seconds,
                line.text.clone(),
                line.words
                    .iter()
                    .map(|word| lrc::LrcWord {
                        time_seconds: word.time_seconds,
                        text: word.text.clone(),
                    })
                    .collect(),
            )
        })
        .collect();

    let active_index = view.active_index;
    let loop_start_index = active_index.unwrap_or(0);
    let two_line_loop_bounds =
        lrc::two_line_loop_bounds(&lrc_lines, loop_start_index, duration_seconds);

    let Some(idx) = active_index else {
        let current = "♪";
        let next = view.lines.first().map(|line| line.text.clone());
        return StageProjection {
            has_synced_lyrics: true,
            active_line_index: None,
            current_line_text: current.to_owned(),
            current_line_markup: glib::markup_escape_text(current).to_string(),
            used_word_timing: false,
            active_word_index: None,
            next_line_text: next,
            two_line_loop_bounds,
        };
    };

    let line = &view.lines[idx];
    let next_line_text = view.lines.get(idx + 1).map(|next| next.text.clone());

    if !line.words.is_empty() {
        let lrc_words = &lrc_lines[idx].words;
        let active_word = lrc::active_word_index(lrc_words, position_seconds);
        let markup = build_word_highlight_markup(&line.words, active_word);
        return StageProjection {
            has_synced_lyrics: true,
            active_line_index: Some(idx),
            current_line_text: line.text.clone(),
            current_line_markup: markup,
            used_word_timing: true,
            active_word_index: active_word,
            next_line_text,
            two_line_loop_bounds,
        };
    }

    StageProjection {
        has_synced_lyrics: true,
        active_line_index: Some(idx),
        current_line_text: line.text.clone(),
        current_line_markup: format!(
            "<span foreground=\"#FFFFFF\" weight=\"bold\">{}</span>",
            glib::markup_escape_text(&line.text)
        ),
        used_word_timing: false,
        active_word_index: None,
        next_line_text,
        two_line_loop_bounds,
    }
}

fn build_word_highlight_markup(
    words: &[okp_session::lyrics::LyricsWordView],
    active_word: Option<usize>,
) -> String {
    let mut out = String::new();
    // Lyrics sit on the stage glass: the active palette's accent as the stage draws thin
    // marks, and the stage's muted ink.
    let accent = palette::active_stage_color("accentFg").hex();
    let muted = palette::active_stage_color("textMuted").hex();
    for (idx, word) in words.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let escaped = glib::markup_escape_text(&word.text);
        match active_word {
            Some(active) if idx == active => {
                out.push_str(&format!("<span foreground=\"{accent}\" weight=\"bold\">"));
                out.push_str(&escaped);
                out.push_str("</span>");
            }
            Some(active) if idx < active => {
                out.push_str("<span foreground=\"#FFFFFF\" weight=\"bold\">");
                out.push_str(&escaped);
                out.push_str("</span>");
            }
            _ => {
                out.push_str(&format!(
                    "<span foreground=\"{muted}\" weight=\"semibold\">"
                ));
                out.push_str(&escaped);
                out.push_str("</span>");
            }
        }
    }
    out
}

/// Toggle or clear the two-line practice loop in mpv for `bounds`.
pub(crate) fn toggle_stage_two_line_loop(
    state: &Rc<RefCell<PlayerState>>,
    bounds: Option<(f64, f64)>,
) -> bool {
    let currently_active = state.borrow().ab_loop.is_active();
    if currently_active {
        let cleared = with_mpv(state, |mpv| mpv.clear_ab_loop());
        if cleared {
            crate::file_choices::looped(&mut state.borrow_mut(), AbLoopState::default());
        }
        return false;
    }
    let Some((start, end)) = bounds else {
        return false;
    };
    let applied = with_mpv(state, |mpv| {
        mpv.set_ab_loop_points(start, end)?;
        let pos = mpv.observed_playback_state().time_pos.unwrap_or(0.0);
        if pos < start || pos >= end {
            mpv.seek_absolute(start)?;
        }
        Ok(())
    });
    if applied {
        let points = AbLoopState {
            a: Some(start),
            b: Some(end),
        };
        crate::file_choices::looped(&mut state.borrow_mut(), points);
    }
    applied
}

/// Settings -> Integration section for the self-hosted Karaoke stem separation service.
pub(crate) fn settings_karaoke_service_section(
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let section = settings_section("Karaoke Service");

    let intro = gtk::Label::new(Some(
        "Karaoke sends a local audio file to your own stem separation service (such as Sonereli) and plays the instrumental back. Leave the URL blank to keep Karaoke off; a token is optional on a trusted network.",
    ));
    intro.add_css_class("okp-update-status");
    intro.set_xalign(0.0);
    intro.set_width_chars(1);
    intro.set_max_width_chars(58);
    intro.set_wrap(true);
    section.append(&intro);

    let url_entry = gtk::Entry::new();
    url_entry.add_css_class("okp-settings-entry");
    url_entry.set_placeholder_text(Some("https://karaoke.example.com"));
    url_entry.set_hexpand(true);
    let url_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    url_row.add_css_class("okp-settings-row");
    let url_label = gtk::Label::new(Some("Service URL"));
    url_label.add_css_class("okp-info-label");
    url_label.set_width_chars(14);
    url_label.set_xalign(0.0);
    url_row.append(&url_label);
    url_row.append(&url_entry);
    section.append(&url_row);

    let token_entry = gtk::PasswordEntry::new();
    token_entry.add_css_class("okp-settings-entry");
    token_entry.set_hexpand(true);
    let token_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    token_row.add_css_class("okp-settings-row");
    let token_label = gtk::Label::new(Some("Service token"));
    token_label.add_css_class("okp-info-label");
    token_label.set_width_chars(14);
    token_label.set_xalign(0.0);
    token_row.append(&token_label);
    token_row.append(&token_entry);
    section.append(&token_row);

    let token_status = gtk::Label::new(None);
    token_status.add_css_class("okp-update-status");
    token_status.set_xalign(0.0);
    token_status.set_wrap(true);
    section.append(&token_status);

    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    status_row.add_css_class("okp-settings-row");
    let status_label = gtk::Label::new(None);
    status_label.add_css_class("okp-update-status");
    status_label.set_xalign(0.0);
    status_label.set_hexpand(true);
    status_label.set_wrap(true);
    let status_pill = gtk::Label::new(None);
    status_pill.set_valign(gtk::Align::Center);
    status_row.append(&status_label);
    status_row.append(&status_pill);
    section.append(&status_row);

    let problem_label = gtk::Label::new(None);
    problem_label.add_css_class("okp-update-status");
    problem_label.set_xalign(0.0);
    problem_label.set_wrap(true);
    problem_label.set_visible(false);
    section.append(&problem_label);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("okp-settings-action-row");
    actions.set_halign(gtk::Align::End);

    let remove_token_button = gtk::Button::with_label("Remove Token");
    remove_token_button.add_css_class("okp-settings-button");
    let test_button = gtk::Button::with_label("Test Connection");
    test_button.add_css_class("okp-settings-button");
    let save_button = gtk::Button::with_label("Save");
    save_button.add_css_class("okp-settings-button");

    actions.append(&remove_token_button);
    actions.append(&test_button);
    actions.append(&save_button);
    section.append(&actions);

    type RefreshServiceView = Rc<dyn Fn(Option<&str>)>;

    let shown_url = Rc::new(RefCell::new(String::new()));
    let refresh_view: RefreshServiceView = {
        let state = Rc::clone(&state);
        let url_entry = url_entry.clone();
        let token_entry = token_entry.clone();
        let token_status = token_status.clone();
        let status_label = status_label.clone();
        let status_pill = status_pill.clone();
        let problem_label = problem_label.clone();
        let remove_token_button = remove_token_button.clone();
        let test_button = test_button.clone();
        let save_button = save_button.clone();
        let shown_url = Rc::clone(&shown_url);
        Rc::new(move |problem: Option<&str>| {
            let view = state.borrow().karaoke.service_view();
            let url = view.service_url.as_deref().unwrap_or("");
            if url_entry.text().as_str() == shown_url.borrow().as_str()
                || url != shown_url.borrow().as_str()
            {
                url_entry.set_text(url);
            }
            *shown_url.borrow_mut() = url.to_owned();
            token_entry.set_property(
                "placeholder-text",
                if view.has_token {
                    format!(
                        "Saved token {} (type to replace)",
                        view.token_hint.as_deref().unwrap_or("••••")
                    )
                } else {
                    "Optional on a trusted network".to_owned()
                },
            );
            token_status.set_text(&if view.has_token {
                format!(
                    "Token saved: {}",
                    view.token_hint.as_deref().unwrap_or("••••")
                )
            } else {
                "No token saved".to_owned()
            });
            let status_text = match view.detail.as_deref() {
                Some(detail) if !detail.is_empty() => format!("{} — {}", view.message, detail),
                _ => view.message.clone(),
            };
            status_label.set_text(&status_text);
            let (pill_text, pill_level) = match view.connection {
                KaraokeConnectionState::Connected => ("Connected", IntegrationStatus::Good),
                KaraokeConnectionState::Untested => ("Configured", IntegrationStatus::Good),
                KaraokeConnectionState::Testing => ("Testing…", IntegrationStatus::Warning),
                KaraokeConnectionState::NotSetUp => ("Off", IntegrationStatus::Warning),
                KaraokeConnectionState::Unreachable
                | KaraokeConnectionState::Unauthorized
                | KaraokeConnectionState::Unexpected => ("Error", IntegrationStatus::Bad),
            };
            crate::integration::set_integration_state_pill(&status_pill, pill_text, pill_level);
            remove_token_button.set_sensitive(view.has_token);
            test_button.set_sensitive(view.can_test);
            save_button.set_sensitive(view.connection != KaraokeConnectionState::Testing);
            if let Some(problem) = problem {
                problem_label.set_text(problem);
                problem_label.set_visible(true);
            } else {
                problem_label.set_visible(false);
            }
        })
    };
    refresh_view(None);

    let read_token_edit = |entry: &gtk::PasswordEntry| -> KaraokeTokenEdit {
        let typed = entry.text();
        if typed.trim().is_empty() {
            KaraokeTokenEdit::Keep {}
        } else {
            KaraokeTokenEdit::Set {
                token: typed.to_string(),
            }
        }
    };

    {
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let url_entry = url_entry.clone();
        let token_entry = token_entry.clone();
        let refresh_view = Rc::clone(&refresh_view);
        save_button.connect_clicked(move |_| {
            let edit = read_token_edit(&token_entry);
            match save_karaoke_service(&state, url_entry.text().as_str(), edit) {
                Ok(()) => {
                    token_entry.set_text("");
                    refresh_view(None);
                    status_toast.show("Karaoke service saved");
                }
                Err(error) => {
                    refresh_view(Some(&error));
                }
            }
        });
    }

    {
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let url_entry = url_entry.clone();
        let token_entry = token_entry.clone();
        let refresh_view = Rc::clone(&refresh_view);
        remove_token_button.connect_clicked(move |_| {
            match save_karaoke_service(
                &state,
                url_entry.text().as_str(),
                KaraokeTokenEdit::Clear {},
            ) {
                Ok(()) => {
                    token_entry.set_text("");
                    refresh_view(None);
                    status_toast.show("Karaoke token removed");
                }
                Err(error) => {
                    refresh_view(Some(&error));
                }
            }
        });
    }

    {
        let state = Rc::clone(&state);
        let url_entry = url_entry.clone();
        let token_entry = token_entry.clone();
        let refresh_view = Rc::clone(&refresh_view);
        test_button.connect_clicked(move |_| {
            let edit = read_token_edit(&token_entry);
            if let Err(error) = save_karaoke_service(&state, url_entry.text().as_str(), edit) {
                refresh_view(Some(&error));
                return;
            }
            token_entry.set_text("");
            let _ = state
                .borrow_mut()
                .karaoke
                .dispatch(&KaraokeAction::TestConnection {});
            refresh_view(None);
        });
    }

    // Refresh while the settings section is alive so async Test Connection results appear.
    let weak_section = section.downgrade();
    let poll_state = Rc::clone(&state);
    let poll_refresh = Rc::clone(&refresh_view);
    glib::timeout_add_local(Duration::from_millis(250), move || {
        if weak_section.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        if poll_state.borrow_mut().karaoke.poll() {
            poll_refresh(None);
        }
        glib::ControlFlow::Continue
    });

    section
}

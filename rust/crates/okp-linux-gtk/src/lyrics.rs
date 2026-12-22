use super::*;

use crate::karaoke::{
    KaraokePreset, STAGE_SPEED_PRESETS, StageProjection, apply_karaoke_preset, project_stage,
    set_karaoke_vocal_level, sync_karaoke_engine, toggle_stage_two_line_loop,
};
use okp_session::karaoke::{KaraokeAction, KaraokeMode, KaraokeState, KaraokeView};

const PAGE_LYRICS: &str = "lyrics";
const PAGE_STAGE: &str = "stage";

/// The audio lyrics surface: an Apple-Music-style overlay that fills the (video-less) plane while an
/// audio file plays, now extended with explicit on-demand Karaoke controls (stem preparation,
/// Original/Karaoke toggle, Solo/Duet presets, Vocals blend slider) and a high-contrast Stage view
/// for synced lyrics (active word highlight with line-level fallback, two-line loop, and practice
/// speed controls).
///
/// The shared [`SessionLyrics`] and [`SessionKaraoke`] coordinators (`okp-session`) own job state,
/// caching, stale-result guards, private-session policy, local LRC precedence, and engine track /
/// audio-graph planning; this module is GTK presentation and input only.
pub(crate) struct LyricsSurface {
    revealer: gtk::Revealer,
    header: gtk::Label,
    origin: gtk::Label,
    karaoke_button: gtk::Button,
    stage_button: gtk::ToggleButton,
    karaoke_strip: KaraokeStripWidgets,
    view_stack: gtk::Stack,
    scroller: gtk::ScrolledWindow,
    list: gtk::Box,
    stage: StageViewWidgets,
    state: LyricsRenderState,
}

struct KaraokeStripWidgets {
    container: gtk::Box,
    title: gtk::Label,
    detail: gtk::Label,
    progress: gtk::ProgressBar,
    action_button: gtk::Button,
    mode_box: gtk::Box,
    original_button: gtk::ToggleButton,
    karaoke_mode_button: gtk::ToggleButton,
    mix_row: gtk::Box,
    solo_button: gtk::Button,
    duet_button: gtk::Button,
    vocal_label: gtk::Label,
    vocal_scale: gtk::Scale,
    vocal_value: gtk::Label,
    blend_note: gtk::Label,
    updating_controls: Rc<Cell<bool>>,
}

struct StageViewWidgets {
    current_label: gtk::Label,
    next_label: gtk::Label,
    loop_button: gtk::ToggleButton,
    speed_buttons: Vec<(f64, gtk::Button)>,
    loop_bounds: Rc<Cell<Option<(f64, f64)>>>,
    updating_loop: Rc<Cell<bool>>,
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
    /// The last rendered Karaoke view, so we only update widgets when state changes.
    rendered_karaoke: RefCell<Option<KaraokeView>>,
    /// The last rendered Stage projection, so word/line highlight updates stay cheap.
    rendered_stage: RefCell<Option<StageProjection>>,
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
            rendered_karaoke: RefCell::new(None),
            rendered_stage: RefCell::new(None),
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

/// The side panel controls the lyrics surface's Up Next button drives.
pub(crate) struct LyricsQueueTarget {
    /// The control bar's side panel toggle (opens or closes the panel).
    pub(crate) panel_toggle: gtk::Button,
    /// The side panel's Up Next tab.
    pub(crate) up_next_tab: gtk::Button,
    /// Whether the user has the side panel open.
    pub(crate) panel_visible: Rc<Cell<bool>>,
    /// The tab the side panel shows.
    pub(crate) panel_mode: Rc<Cell<SidePanelMode>>,
}

/// What one press of the lyrics surface's Up Next button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UpNextButtonSteps {
    /// Press the side panel toggle (open it when closed, close it when it already shows Up Next).
    pub(crate) toggle_panel: bool,
    /// Select the Up Next tab after any toggle.
    pub(crate) select_up_next: bool,
}

/// The button promises the playback list, so it always lands on Up Next: a closed panel opens on
/// Up Next (the panel's own toggle would pick Chapters for media that has them), an open panel on
/// Chapters switches tab, and a second press on an open Up Next closes it again.
pub(crate) fn up_next_button_steps(panel_visible: bool, mode: SidePanelMode) -> UpNextButtonSteps {
    match (panel_visible, mode) {
        (true, SidePanelMode::UpNext) => UpNextButtonSteps {
            toggle_panel: true,
            select_up_next: false,
        },
        (true, SidePanelMode::Chapters) => UpNextButtonSteps {
            toggle_panel: false,
            select_up_next: true,
        },
        (false, _) => UpNextButtonSteps {
            toggle_panel: true,
            select_up_next: true,
        },
    }
}

/// Build the lyrics + karaoke + stage surface.
pub(crate) fn build_lyrics_surface(
    state: Rc<RefCell<PlayerState>>,
    queue_target: LyricsQueueTarget,
) -> LyricsSurface {
    let lrclib_base_url = state.borrow().settings.lrclib_base_url();

    let header = gtk::Label::new(Some("LYRICS"));
    header.add_css_class("okp-lyrics-header");

    // Where a fetched sheet came from (LRCLIB, cache, or Karaoke).
    let origin = gtk::Label::new(None);
    origin.add_css_class("okp-lyrics-origin");
    origin.set_valign(gtk::Align::Center);
    origin.set_visible(false);

    let title_group = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    title_group.set_valign(gtk::Align::Center);
    title_group.append(&header);
    title_group.append(&origin);

    let karaoke_button = gtk::Button::with_label("Karaoke");
    karaoke_button.add_css_class("okp-lyrics-tool-button");
    karaoke_button.set_tooltip_text(Some("Prepare or toggle Karaoke instrumental"));
    {
        let state = Rc::clone(&state);
        karaoke_button.connect_clicked(move |_| {
            let current = state.borrow().karaoke.view();
            let action = match current.state {
                KaraokeState::Ready => KaraokeAction::SetMode {
                    mode: if current.mode == KaraokeMode::Instrumental {
                        KaraokeMode::Original
                    } else {
                        KaraokeMode::Instrumental
                    },
                },
                KaraokeState::Idle | KaraokeState::Failed | KaraokeState::Cancelled => {
                    KaraokeAction::Start {}
                }
                _ => return,
            };
            let _ = state.borrow_mut().karaoke.dispatch(&action);
            sync_karaoke_engine(&state);
        });
    }

    let stage_button = gtk::ToggleButton::with_label("Stage");
    stage_button.add_css_class("okp-lyrics-tool-button");
    stage_button.set_tooltip_text(Some("Switch between Lyrics and Stage view"));

    let queue_button = gtk::Button::from_icon_name("okp-view-list-symbolic");
    queue_button.add_css_class("okp-lyrics-tool-button");
    queue_button.set_tooltip_text(Some("Show current playback list (Up Next)"));
    {
        queue_button.connect_clicked(move |_| {
            let steps = up_next_button_steps(
                queue_target.panel_visible.get(),
                queue_target.panel_mode.get(),
            );
            if steps.toggle_panel {
                queue_target.panel_toggle.emit_clicked();
            }
            if steps.select_up_next {
                queue_target.up_next_tab.emit_clicked();
            }
        });
    }

    let tools_group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tools_group.set_valign(gtk::Align::Center);
    tools_group.append(&karaoke_button);
    tools_group.append(&stage_button);
    tools_group.append(&queue_button);

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);

    let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header_row.add_css_class("okp-lyrics-topbar");
    header_row.set_hexpand(true);
    header_row.append(&title_group);
    header_row.append(&spacer);
    header_row.append(&tools_group);

    let karaoke_strip = build_karaoke_strip(Rc::clone(&state));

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

    let view_stack = gtk::Stack::new();
    view_stack.set_hexpand(true);
    view_stack.set_vexpand(true);
    view_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    view_stack.set_transition_duration(140);
    view_stack.add_named(&scroller, Some(PAGE_LYRICS));

    let (stage_container, stage) = build_stage_view(Rc::clone(&state), {
        let stack = view_stack.clone();
        let stage_toggle = stage_button.clone();
        move || {
            stack.set_visible_child_name(PAGE_LYRICS);
            if stage_toggle.is_active() {
                stage_toggle.set_active(false);
            }
        }
    });
    view_stack.add_named(&stage_container, Some(PAGE_STAGE));
    view_stack.set_visible_child_name(PAGE_LYRICS);

    {
        let stack = view_stack.clone();
        stage_button.connect_toggled(move |button| {
            let target = if button.is_active() {
                PAGE_STAGE
            } else {
                PAGE_LYRICS
            };
            stack.set_visible_child_name(target);
        });
    }

    // The scrim background lives on the revealer itself (the proven empty-surface pattern) so it
    // fills the whole plane; the content column expands up to a comfortable reading width while
    // shrinking cleanly on narrow windows.
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.add_css_class("okp-lyrics-content");
    content.set_halign(gtk::Align::Fill);
    content.set_valign(gtk::Align::Fill);
    content.set_hexpand(true);
    content.set_vexpand(true);
    content.append(&header_row);
    content.append(&karaoke_strip.container);
    content.append(&view_stack);

    let revealer = gtk::Revealer::new();
    revealer.add_css_class("okp-lyrics-surface");
    revealer.set_halign(gtk::Align::Fill);
    revealer.set_valign(gtk::Align::Fill);
    revealer.set_transition_duration(180);
    revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
    revealer.set_reveal_child(false);
    revealer.set_can_target(false);
    revealer.set_sensitive(false);
    // The scrim background lives on the revealer, so a collapsed child alone is not
    // enough: the full-size overlay would still paint over video and the welcome canvas.
    revealer.set_visible(false);
    revealer.set_child(Some(&content));

    LyricsSurface {
        revealer,
        header,
        origin,
        karaoke_button,
        stage_button,
        karaoke_strip,
        view_stack,
        scroller,
        list,
        stage,
        state: LyricsRenderState::new(lrclib_base_url),
    }
}

fn build_karaoke_strip(state: Rc<RefCell<PlayerState>>) -> KaraokeStripWidgets {
    let updating_controls = Rc::new(Cell::new(false));

    let title = gtk::Label::new(None);
    title.add_css_class("okp-karaoke-title");
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);

    let detail = gtk::Label::new(None);
    detail.add_css_class("okp-karaoke-detail");
    detail.set_xalign(0.0);
    detail.set_wrap(true);
    detail.set_visible(false);

    let text_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_col.set_hexpand(true);
    text_col.append(&title);
    text_col.append(&detail);

    let action_button = gtk::Button::with_label("Cancel");
    action_button.add_css_class("okp-karaoke-action");
    action_button.set_valign(gtk::Align::Center);
    {
        let state = Rc::clone(&state);
        action_button.connect_clicked(move |_| {
            let current = state.borrow().karaoke.view();
            let action = if matches!(
                current.state,
                KaraokeState::Checking
                    | KaraokeState::Uploading
                    | KaraokeState::Processing
                    | KaraokeState::Downloading
            ) {
                KaraokeAction::Cancel {}
            } else {
                KaraokeAction::Start {}
            };
            let _ = state.borrow_mut().karaoke.dispatch(&action);
            sync_karaoke_engine(&state);
        });
    }

    let original_button = gtk::ToggleButton::with_label("Original");
    original_button.add_css_class("okp-karaoke-segment");
    let karaoke_mode_button = gtk::ToggleButton::with_label("Karaoke");
    karaoke_mode_button.add_css_class("okp-karaoke-segment");
    karaoke_mode_button.set_group(Some(&original_button));

    {
        let state = Rc::clone(&state);
        let guard = Rc::clone(&updating_controls);
        original_button.connect_toggled(move |button| {
            if guard.get() || !button.is_active() {
                return;
            }
            let _ = state
                .borrow_mut()
                .karaoke
                .dispatch(&KaraokeAction::SetMode {
                    mode: KaraokeMode::Original,
                });
            sync_karaoke_engine(&state);
        });
    }
    {
        let state = Rc::clone(&state);
        let guard = Rc::clone(&updating_controls);
        karaoke_mode_button.connect_toggled(move |button| {
            if guard.get() || !button.is_active() {
                return;
            }
            let _ = state
                .borrow_mut()
                .karaoke
                .dispatch(&KaraokeAction::SetMode {
                    mode: KaraokeMode::Instrumental,
                });
            sync_karaoke_engine(&state);
        });
    }

    let mode_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    mode_box.add_css_class("okp-karaoke-segments");
    mode_box.set_valign(gtk::Align::Center);
    mode_box.append(&original_button);
    mode_box.append(&karaoke_mode_button);

    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top_row.append(&text_col);
    top_row.append(&action_button);
    top_row.append(&mode_box);

    let progress = gtk::ProgressBar::new();
    progress.add_css_class("okp-karaoke-progress");
    progress.set_hexpand(true);
    progress.set_visible(false);

    let solo_button = gtk::Button::with_label("Solo");
    solo_button.add_css_class("okp-karaoke-preset");
    solo_button.set_tooltip_text(Some("Pure instrumental (0% vocals)"));
    {
        let state = Rc::clone(&state);
        solo_button.connect_clicked(move |_| {
            apply_karaoke_preset(&state, KaraokePreset::Solo);
        });
    }

    let duet_button = gtk::Button::with_label("Duet");
    duet_button.add_css_class("okp-karaoke-preset");
    duet_button.set_tooltip_text(Some("Instrumental with guide vocals (35%)"));
    {
        let state = Rc::clone(&state);
        duet_button.connect_clicked(move |_| {
            apply_karaoke_preset(&state, KaraokePreset::Duet);
        });
    }

    let vocal_label = gtk::Label::new(Some("Vocals"));
    vocal_label.add_css_class("okp-karaoke-vocal-label");

    let vocal_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 5.0);
    vocal_scale.add_css_class("okp-karaoke-vocal-scale");
    vocal_scale.set_draw_value(false);
    vocal_scale.set_hexpand(true);
    vocal_scale.set_round_digits(0);

    let vocal_value = gtk::Label::new(Some("0%"));
    vocal_value.add_css_class("okp-karaoke-vocal-value");
    vocal_value.set_width_chars(4);
    vocal_value.set_xalign(1.0);

    {
        let state = Rc::clone(&state);
        let guard = Rc::clone(&updating_controls);
        let value_label = vocal_value.clone();
        vocal_scale.connect_value_changed(move |scale| {
            let level = ((scale.value() / 5.0).round() * 5.0).clamp(0.0, 100.0) as u8;
            value_label.set_text(&format!("{level}%"));
            if guard.get() {
                return;
            }
            set_karaoke_vocal_level(&state, level);
        });
    }

    let mix_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    mix_row.add_css_class("okp-karaoke-mix-row");
    mix_row.append(&solo_button);
    mix_row.append(&duet_button);
    mix_row.append(&vocal_label);
    mix_row.append(&vocal_scale);
    mix_row.append(&vocal_value);
    mix_row.set_visible(false);

    let blend_note = gtk::Label::new(None);
    blend_note.add_css_class("okp-karaoke-detail");
    blend_note.set_xalign(0.0);
    blend_note.set_wrap(true);
    blend_note.set_visible(false);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 6);
    container.add_css_class("okp-karaoke-strip");
    container.set_hexpand(true);
    container.append(&top_row);
    container.append(&progress);
    container.append(&mix_row);
    container.append(&blend_note);
    container.set_visible(false);

    KaraokeStripWidgets {
        container,
        title,
        detail,
        progress,
        action_button,
        mode_box,
        original_button,
        karaoke_mode_button,
        mix_row,
        solo_button,
        duet_button,
        vocal_label,
        vocal_scale,
        vocal_value,
        blend_note,
        updating_controls,
    }
}

fn build_stage_view(
    state: Rc<RefCell<PlayerState>>,
    on_return_to_lyrics: impl Fn() + 'static,
) -> (gtk::Box, StageViewWidgets) {
    let current_label = gtk::Label::new(None);
    current_label.add_css_class("okp-stage-current");
    current_label.set_wrap(true);
    current_label.set_justify(gtk::Justification::Center);
    current_label.set_halign(gtk::Align::Center);
    current_label.set_hexpand(true);

    let next_label = gtk::Label::new(None);
    next_label.add_css_class("okp-stage-next");
    next_label.set_wrap(true);
    next_label.set_justify(gtk::Justification::Center);
    next_label.set_halign(gtk::Align::Center);
    next_label.set_hexpand(true);

    let lyrics_center = gtk::Box::new(gtk::Orientation::Vertical, 18);
    lyrics_center.add_css_class("okp-stage-lines");
    lyrics_center.set_valign(gtk::Align::Center);
    lyrics_center.set_vexpand(true);
    lyrics_center.set_hexpand(true);
    lyrics_center.append(&current_label);
    lyrics_center.append(&next_label);

    let loop_bounds: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));
    let updating_loop = Rc::new(Cell::new(false));
    let loop_button = gtk::ToggleButton::with_label("2-Line Loop");
    loop_button.add_css_class("okp-stage-control");
    loop_button.set_tooltip_text(Some("Loop the current and next lyric lines"));
    {
        let state = Rc::clone(&state);
        let bounds = Rc::clone(&loop_bounds);
        let guard = Rc::clone(&updating_loop);
        loop_button.connect_toggled(move |button| {
            if guard.get() {
                return;
            }
            let active = toggle_stage_two_line_loop(&state, bounds.get());
            guard.set(true);
            button.set_active(active);
            guard.set(false);
        });
    }

    let mut speed_buttons = Vec::with_capacity(STAGE_SPEED_PRESETS.len());
    let speed_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    speed_box.add_css_class("okp-stage-speed-group");
    for speed in STAGE_SPEED_PRESETS {
        let button = gtk::Button::with_label(&format_speed(speed));
        button.add_css_class("okp-stage-control");
        let speed_state = Rc::clone(&state);
        button.connect_clicked(move |_| {
            set_playback_speed_from_ui(&speed_state, speed);
        });
        speed_box.append(&button);
        speed_buttons.push((speed, button));
    }

    let back_button = gtk::Button::with_label("Back to Lyrics");
    back_button.add_css_class("okp-stage-control");
    back_button.connect_clicked(move |_| {
        on_return_to_lyrics();
    });

    let practice_bar = gtk::FlowBox::new();
    practice_bar.add_css_class("okp-stage-controls");
    practice_bar.set_selection_mode(gtk::SelectionMode::None);
    practice_bar.set_halign(gtk::Align::Center);
    practice_bar.set_row_spacing(6);
    practice_bar.set_column_spacing(8);
    practice_bar.set_max_children_per_line(6);
    practice_bar.insert(&loop_button, -1);
    practice_bar.insert(&speed_box, -1);
    practice_bar.insert(&back_button, -1);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 16);
    container.add_css_class("okp-stage-surface");
    container.set_hexpand(true);
    container.set_vexpand(true);
    container.append(&lyrics_center);
    container.append(&practice_bar);

    (
        container,
        StageViewWidgets {
            current_label,
            next_label,
            loop_button,
            speed_buttons,
            loop_bounds,
            updating_loop,
        },
    )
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

    /// Reconcile the surface against the current media: update Karaoke & Lyrics coordinators,
    /// apply planned Karaoke engine steps, hide the surface for video / no media, reveal it for
    /// audio, (re)build the sheet when the projected view changes, and update active highlights
    /// in both Lyrics and Stage views. A song the browse pages cover keeps its sheet and its
    /// chosen view, but shows neither until `on_canvas`.
    pub(crate) fn update(&self, state: &Rc<RefCell<PlayerState>>, on_canvas: bool) {
        if self.state.preview_frozen.get() {
            if current_audio_path(state).is_some() {
                self.state.preview_frozen.set(false);
            } else {
                return;
            }
        }

        let path = current_audio_path(state);
        let (metadata, duration, speed, ab_loop_active, private_session) = {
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
                playback.and_then(|playback| playback.speed).unwrap_or(1.0),
                state.ab_loop.is_active(),
                state.private_session,
            )
        };
        let source = path.as_deref().map(MediaSource::local);

        let (karaoke_view, karaoke_lyrics) = {
            let mut st = state.borrow_mut();
            st.karaoke.observe(
                source.as_ref(),
                source.is_some(),
                metadata.title.as_deref(),
                private_session,
            );
            st.karaoke.poll();
            let lyrics = st.karaoke.take_lyrics();
            let view = st.karaoke.view();
            (view, lyrics)
        };
        sync_karaoke_engine(state);

        let position = observed_position(state);
        let view = {
            let mut coordinator = self.state.coordinator.borrow_mut();
            if let Some((src, lyrics)) = karaoke_lyrics {
                coordinator.set_karaoke(src.as_ref(), lyrics);
            }
            coordinator.poll();
            coordinator.observe(
                source.as_ref(),
                source.as_ref().map(|_| &metadata),
                duration,
                private_session,
            );
            coordinator.lookup_view(Some(position))
        };

        if source.is_none() {
            self.hide();
            return;
        }
        if !on_canvas {
            self.revealer.set_can_target(false);
            self.revealer.set_visible(false);
            return;
        }

        self.reveal();
        self.render_karaoke(&karaoke_view);
        self.render_stage(&view, position, duration, speed, ab_loop_active);
        self.render(view, state);
    }

    fn reveal(&self) {
        self.revealer.set_visible(true);
        self.revealer.set_sensitive(true);
        self.revealer.set_reveal_child(true);
        self.revealer.set_can_target(true);
    }

    fn hide(&self) {
        self.revealer.set_reveal_child(false);
        self.revealer.set_can_target(false);
        self.revealer.set_sensitive(false);
        self.revealer.set_visible(false);
        if self.view_stack.visible_child_name().as_deref() != Some(PAGE_LYRICS) {
            self.view_stack.set_visible_child_name(PAGE_LYRICS);
            self.stage_button.set_active(false);
        }
        if self.state.rendered.borrow().is_none() {
            return;
        }
        self.state.rendered.replace(None);
        self.state.rendered_karaoke.replace(None);
        self.state.rendered_stage.replace(None);
        clear_list_box_children(&self.list);
        self.state.rows.borrow_mut().clear();
        self.state.active.set(None);
    }

    fn render_karaoke(&self, view: &KaraokeView) {
        let running = matches!(
            view.state,
            KaraokeState::Checking
                | KaraokeState::Uploading
                | KaraokeState::Processing
                | KaraokeState::Downloading
        );
        if running && view.progress.is_none() {
            self.karaoke_strip.progress.pulse();
        }
        if self.state.rendered_karaoke.borrow().as_ref() == Some(view) {
            return;
        }
        self.state.rendered_karaoke.replace(Some(view.clone()));

        let instrumental =
            view.state == KaraokeState::Ready && view.mode == KaraokeMode::Instrumental;
        self.karaoke_button
            .set_sensitive(view.state != KaraokeState::Unavailable && !running);
        self.karaoke_button.set_label(match view.state {
            KaraokeState::Ready if instrumental => "Original",
            KaraokeState::Ready => "Karaoke",
            KaraokeState::Failed | KaraokeState::Cancelled => "Try Karaoke",
            _ => "Karaoke",
        });
        if instrumental {
            self.karaoke_button.add_css_class("is-active");
        } else {
            self.karaoke_button.remove_css_class("is-active");
        }

        let strip_visible = !matches!(view.state, KaraokeState::Unavailable | KaraokeState::Idle);
        self.karaoke_strip.container.set_visible(strip_visible);
        if !strip_visible {
            return;
        }

        self.karaoke_strip
            .title
            .set_text(view.message.as_deref().unwrap_or("Karaoke"));
        let detail = view.detail.as_deref().unwrap_or("");
        self.karaoke_strip.detail.set_text(detail);
        self.karaoke_strip.detail.set_visible(!detail.is_empty());

        self.karaoke_strip.progress.set_visible(running);
        if running {
            if let Some(fraction) = view.progress {
                self.karaoke_strip
                    .progress
                    .set_fraction(fraction.clamp(0.0, 1.0));
            } else {
                self.karaoke_strip.progress.pulse();
            }
        }

        let action_label = if running && view.can_cancel {
            Some("Cancel")
        } else if matches!(view.state, KaraokeState::Failed | KaraokeState::Cancelled)
            && view.can_start
        {
            Some("Try Again")
        } else {
            None
        };
        self.karaoke_strip
            .action_button
            .set_visible(action_label.is_some());
        if let Some(label) = action_label {
            self.karaoke_strip.action_button.set_label(label);
        }

        let ready = view.state == KaraokeState::Ready;
        self.karaoke_strip.mode_box.set_visible(ready);
        self.karaoke_strip.updating_controls.set(true);
        if ready {
            self.karaoke_strip
                .original_button
                .set_active(view.mode == KaraokeMode::Original);
            self.karaoke_strip
                .karaoke_mode_button
                .set_active(view.mode == KaraokeMode::Instrumental);
        }

        let vocals_available = ready && view.has_vocals && view.blend_note.is_none();
        self.karaoke_strip.mix_row.set_visible(ready);
        self.karaoke_strip.solo_button.set_sensitive(ready);
        self.karaoke_strip
            .duet_button
            .set_sensitive(vocals_available);
        self.karaoke_strip.vocal_label.set_sensitive(view.can_blend);
        self.karaoke_strip.vocal_scale.set_sensitive(view.can_blend);
        self.karaoke_strip.vocal_value.set_sensitive(view.can_blend);
        self.karaoke_strip
            .vocal_scale
            .set_value(f64::from(view.vocal_level));
        self.karaoke_strip
            .vocal_value
            .set_text(&format!("{}%", view.vocal_level));
        self.karaoke_strip.updating_controls.set(false);

        if ready && let Some(note) = view.blend_note.as_deref() {
            self.karaoke_strip.blend_note.set_text(note);
            self.karaoke_strip.blend_note.set_visible(true);
        } else {
            self.karaoke_strip.blend_note.set_visible(false);
        }
    }

    fn render_stage(
        &self,
        view: &LyricsLookupView,
        position_seconds: f64,
        duration_seconds: Option<f64>,
        speed: f64,
        ab_loop_active: bool,
    ) {
        let projection = project_stage(view, position_seconds, duration_seconds);
        self.stage.loop_bounds.set(projection.two_line_loop_bounds);
        self.stage
            .loop_button
            .set_sensitive(projection.two_line_loop_bounds.is_some() || ab_loop_active);
        self.stage.updating_loop.set(true);
        self.stage.loop_button.set_active(ab_loop_active);
        self.stage.updating_loop.set(false);

        for (preset, button) in &self.stage.speed_buttons {
            if speed_matches(speed, *preset) {
                button.add_css_class("is-active");
            } else {
                button.remove_css_class("is-active");
            }
        }

        if self.state.rendered_stage.borrow().as_ref() == Some(&projection) {
            return;
        }
        self.stage
            .current_label
            .set_markup(&projection.current_line_markup);
        if let Some(next) = projection.next_line_text.as_deref() {
            self.stage.next_label.set_text(next);
            self.stage.next_label.set_visible(true);
        } else {
            self.stage.next_label.set_text("");
            self.stage.next_label.set_visible(false);
        }
        self.state.rendered_stage.replace(Some(projection));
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
        let preview = preview_lookup_view(lyrics_preview_view(mode));
        self.render_stage(&preview, 17.5, Some(45.0), 1.0, false);
        self.render(preview, state);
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
        stage: Vec::new(),
        practice: None,
        lookup_in_flight: false,
        can_lookup_online: false,
        private_session: false,
    }
}

/// The badge beside the header for a sheet that came from LRCLIB, its cache, or Karaoke.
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
                    LyricsAction::Practice { .. } => "practice",
                    LyricsAction::LoopPhrase { .. } => "loop-phrase",
                    LyricsAction::EndPhrase { .. } => "end-phrase",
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

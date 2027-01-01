use super::*;

use okp_core::interaction_geometry as geometry;
use okp_core::settings_geometry;

#[derive(Clone)]
pub(crate) struct SettingsPageBuilder {
    parent: glib::WeakRef<gtk::ApplicationWindow>,
    window: glib::WeakRef<gtk::Window>,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    /// Shared with [`SettingsAutoHeight`], which raises it when the window moves to a taller
    /// monitor. A page built afterwards has to be allowed the new room too.
    max_body_height: Rc<Cell<i32>>,
}

impl SettingsPageBuilder {
    pub(crate) fn ensure_page(&self, stack: &gtk::Stack, page: SettingsPage) {
        if stack.child_by_name(page.id()).is_some() {
            return;
        }
        let Some(parent) = self.parent.upgrade() else {
            return;
        };
        let Some(window) = self.window.upgrade() else {
            return;
        };

        let content = match page {
            SettingsPage::About => settings_about_section(
                &parent,
                Rc::clone(&self.state),
                Rc::clone(&self.status_toast),
            ),
            SettingsPage::Appearance => {
                let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
                page.add_css_class("okp-settings-page");
                page.append(&settings_appearance_section(
                    &window,
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page
            }
            SettingsPage::Advanced => {
                settings_advanced_page(Rc::clone(&self.state), Rc::clone(&self.status_toast))
            }
            SettingsPage::Updates => {
                settings_updates_page(Rc::clone(&self.state), Rc::clone(&self.status_toast))
            }
            SettingsPage::Playback => {
                let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
                page.add_css_class("okp-settings-page");
                let playback = settings_section("Playback");
                playback.append(&settings_resume_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                playback.append(&settings_auto_advance_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                playback.append(&settings_repeat_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                playback.append(&settings_shuffle_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                playback.append(&settings_gapless_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                playback.append(&settings_volume_row(Rc::clone(&self.state)));
                page.append(&playback);
                page
            }
            SettingsPage::Subtitles => settings_subtitles_page(
                &parent,
                Rc::clone(&self.state),
                Rc::clone(&self.status_toast),
            ),
            SettingsPage::Video => {
                let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
                page.add_css_class("okp-settings-page");
                let video = settings_section("Video");
                video.append(&settings_hwdec_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                video.append(&settings_hdr_handling_row());
                for adjustment in PictureAdjustment::ALL {
                    video.append(&settings_video_adjustment_row(
                        adjustment,
                        Rc::clone(&self.state),
                        Rc::clone(&self.status_toast),
                    ));
                }
                page.append(&video);
                page.append(&settings_screenshot_section(
                    &window,
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page
            }
            SettingsPage::Audio => {
                settings_audio_page(Rc::clone(&self.state), Rc::clone(&self.status_toast))
            }
            SettingsPage::Shortcuts => {
                let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
                page.add_css_class("okp-settings-page");
                page.append(&settings_shortcuts_section(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page
            }
            SettingsPage::Integration => {
                let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
                page.add_css_class("okp-settings-page");
                page.append(&settings_integration_section(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page.append(&crate::remote_control::settings_section(
                    &self.state,
                    &self.status_toast,
                ));
                page.append(&settings_jellyfin_section(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page.append(&settings_replay_cache_section(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page.append(&settings_youtube_access_section(
                    &window,
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page.append(&crate::youtube_view::suggestions_settings_section(
                    &self.state,
                    &self.status_toast,
                ));
                page.append(&karaoke::settings_karaoke_service_section(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));

                let privacy = settings_section("Privacy");
                let detail = gtk::Label::new(Some(
                    "OK Player remembers what you watched so it can resume and show Continue Watching. Private sessions pause new recording; existing history stays readable.",
                ));
                detail.add_css_class("okp-update-status");
                detail.set_xalign(0.0);
                detail.set_width_chars(1);
                detail.set_max_width_chars(58);
                detail.set_wrap(true);
                privacy.append(&detail);
                privacy.append(&settings_private_session_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                privacy.append(&settings_history_retention_row(
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                privacy.append(&settings_clear_history_row(
                    &parent,
                    Rc::clone(&self.state),
                    Rc::clone(&self.status_toast),
                ));
                page.append(&privacy);

                let storage = settings_section("Storage");
                let settings_path = self
                    .state
                    .borrow()
                    .settings
                    .path()
                    .to_string_lossy()
                    .into_owned();
                storage.append(&settings_value_row("Settings file", &settings_path));
                page.append(&storage);
                page
            }
        };

        stack.add_named(
            &settings_scroller(&content, self.max_body_height.get()),
            Some(page.id()),
        );
    }
}

pub(crate) fn open_settings_window(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    open_settings_window_at_page(parent, state, status_toast, None);
}

pub(crate) fn open_settings_window_at_page(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    requested_page: Option<SettingsPage>,
) {
    let started = Instant::now();
    let initial_page = requested_page
        .or_else(|| {
            env::var("OKP_OPEN_SETTINGS_PAGE_ON_STARTUP")
                .ok()
                .and_then(|page| normalized_settings_page(&page))
        })
        .unwrap_or(SettingsPage::About);
    let page_id = initial_page.id();

    if let Some(window) = existing_companion_window(&state, CompanionWindowKind::Settings) {
        if let Some(page) = requested_page {
            let switcher = state.borrow().settings_page_switcher.clone();
            if let Some(switch) = switcher {
                switch(page);
            }
        }
        let already_mapped = window.is_mapped();
        if !already_mapped {
            begin_companion_map_timing(
                &state,
                CompanionWindowKind::Settings,
                page_id,
                started,
                true,
            );
        }
        window.present();
        if already_mapped {
            eprintln!(
                "okp-companion-map: kind=settings page={page_id} warm=true ms={}",
                started.elapsed().as_millis()
            );
        }
        eprintln!(
            "okp-companion-present: kind=settings page={page_id} warm=true ms={}",
            started.elapsed().as_millis()
        );
        return;
    }

    let work_area_height = settings_window_height_cap(parent);
    let max_body_height = Rc::new(Cell::new(
        (work_area_height - SETTINGS_TITLEBAR_HEIGHT).max(1),
    ));
    let window = build_companion_window(parent, &state, CompanionWindowKind::Settings, "Settings");
    window.add_css_class("okp-settings-window");
    apply_live_appearance_to_window(&window, &state.borrow().settings);
    watch_system_settings_theme(&window, Rc::clone(&state));

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("okp-settings-root");
    root.set_overflow(gtk::Overflow::Hidden);

    let titlebar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    titlebar.add_css_class("okp-settings-titlebar");
    // GTK adds the 1px bottom border outside the requested content box.
    titlebar.set_height_request(SETTINGS_TITLEBAR_HEIGHT - 1);
    let title = gtk::Label::new(Some("Settings"));
    title.add_css_class("okp-settings-titlebar-label");
    title.set_xalign(0.0);
    titlebar.append(&title);
    // A desktop that frames windows itself already gives Settings a titlebar with its
    // buttons; a second row of the same buttons below it reads as a doubled frame.
    let desktop_framed = window_frame::desktop_draws_window_buttons();
    if desktop_framed {
        window.add_css_class("is-desktop-framed");
    } else {
        root.append(&titlebar);
    }

    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.add_css_class("okp-settings-body");
    body.set_hexpand(true);

    let stack = gtk::Stack::new();
    stack.add_css_class("okp-settings-stack");
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_hexpand(true);
    stack.set_vexpand(true);

    let page_builder = Rc::new(SettingsPageBuilder {
        parent: parent.downgrade(),
        window: window.downgrade(),
        state: Rc::clone(&state),
        status_toast: Rc::clone(&status_toast),
        max_body_height: Rc::clone(&max_body_height),
    });
    page_builder.ensure_page(&stack, initial_page);

    stack.set_visible_child_name(initial_page.id());
    {
        let switch_builder = Rc::clone(&page_builder);
        let switch_stack = stack.clone();
        state.borrow_mut().settings_page_switcher = Some(Rc::new(move |page| {
            switch_builder.ensure_page(&switch_stack, page);
            switch_stack.set_visible_child_name(page.id());
        }));
    }
    let cleanup_state = Rc::clone(&state);
    window.connect_destroy(move |_| {
        let mut state = cleanup_state.borrow_mut();
        state.settings_page_switcher = None;
        state.mpv_conf_edit = None;
    });
    let (rail, search, nav_buttons) =
        settings_nav_rail(&stack, initial_page, Rc::clone(&page_builder));
    connect_settings_search_shortcut(&window, &search);
    if desktop_framed {
        let heading = gtk::Label::new(Some("Settings"));
        heading.add_css_class("okp-settings-rail-heading");
        heading.set_xalign(0.0);
        rail.prepend(&heading);
    }
    let rail_frame = settings_nav_rail_frame(rail, max_body_height.get());
    body.append(&rail_frame);

    // The page keeps no minimum width of its own: in a narrow tile the rail folds into the
    // page picker above it and the page takes the window's width.
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.set_hexpand(true);
    let picker = settings_page_picker(&stack, initial_page, Rc::clone(&page_builder));
    picker.set_visible(false);
    column.append(&picker);
    stack.set_hexpand(true);
    stack.set_vexpand(false);
    column.append(&stack);
    body.append(&column);
    root.append(&body);
    connect_settings_rail_fold(&window, &rail_frame, &picker, &stack);

    let window_overlay = gtk::Overlay::new();
    window_overlay.set_child(Some(&root));
    if desktop_framed {
        // Without its own close button the window still closes from the keyboard. Bubble
        // phase leaves Escape to a focused search entry first.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let escape_window = window.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape && modifiers.is_empty() {
                if let Some(window) = escape_window.upgrade() {
                    window.close();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);
    } else {
        window_overlay.add_overlay(&captionless_window_drag_layer(&window));
        window_overlay.add_overlay(&settings_window_controls(&window));
    }
    // The titlebar controls include transparent padding right up to the
    // corners. Keep that padding from swallowing a resize gesture.
    add_companion_window_resize_zones(&window_overlay, &window);
    window.set_child(Some(&window_overlay));
    connect_companion_play_pause_space(&window, Rc::clone(&state));
    // Place initial focus on the active navigation control rather than the rail's
    // SearchEntry (the first focusable widget in tree order), so Space dispatches
    // Play/Pause immediately when Settings opens while explicit search focus (click,
    // Tab, Ctrl+F) still owns Space for typing.
    let map_stack = stack.clone();
    let map_rail_frame = rail_frame.clone();
    let map_nav_buttons = Rc::clone(&nav_buttons);
    let map_picker = picker.clone();
    window.connect_map(move |window| {
        focus_settings_navigation(
            window,
            &map_stack,
            &map_rail_frame,
            &map_nav_buttons,
            &map_picker,
        );
    });
    focus_settings_navigation(&window, &stack, &rail_frame, &nav_buttons, &picker);

    let auto_height = SettingsAutoHeight::connect(
        &window,
        &root,
        SettingsBodyCaps {
            stack: stack.clone(),
            rail_frame,
            max_body_height,
        },
        work_area_height,
    );
    let resize_stack = stack.clone();
    let resize_height = Rc::clone(&auto_height);
    stack.connect_visible_child_name_notify(move |_| {
        resize_stack.queue_resize();
        resize_height.fit_to_content();
    });
    auto_height.fit_to_content();
    connect_settings_geometry_diagnostics(&window, &stack);

    begin_companion_map_timing(
        &state,
        CompanionWindowKind::Settings,
        page_id,
        started,
        false,
    );
    window.present();
    eprintln!(
        "okp-companion-present: kind=settings page={page_id} warm=false ms={}",
        started.elapsed().as_millis()
    );
}

/// Light or dark as the player itself is: the palette decides, not the system alone.
pub(crate) fn apply_settings_window_theme(
    window: &gtk::Window,
    settings: &settings::SettingsStore,
) {
    apply_dark_and_contrast_classes(window, resolve_live_appearance(settings).is_dark());
}

/// For a window GTK paints in its own theme: our controls in it follow GTK, not the
/// player's palette, or their text would be light on GTK's light background. GTK's own
/// text colour answers for every way a desktop can ask for a dark theme.
pub(crate) fn apply_native_window_theme(window: &gtk::Window) {
    let ink = window.color();
    let dark = (ink.red() + ink.green() + ink.blue()) / 3.0 > 0.5;
    apply_dark_and_contrast_classes(window, dark);
}

pub(crate) fn resolve_live_appearance(
    settings: &settings::SettingsStore,
) -> okp_core::settings::ResolvedAppearance {
    let system_dark = match settings_theme_override() {
        Some(AppearanceTheme::Light) => false,
        Some(AppearanceTheme::Dark) => true,
        _ => match env::var("OKP_IDLE_THEME").ok().as_deref() {
            Some("light") => false,
            Some("dark") => true,
            _ => gtk_or_portal_dark_theme(),
        },
    };
    let desktop_dark = crate::desktop_theme::current().map(|theme| theme.dark);
    if let Some(override_palette) = env_palette_override() {
        return match override_palette {
            okp_core::settings::AppearancePalette::BeFeast => {
                let dark = match settings_theme_override()
                    .or_else(|| match env::var("OKP_IDLE_THEME").ok().as_deref() {
                        Some("light") => Some(AppearanceTheme::Light),
                        Some("dark") => Some(AppearanceTheme::Dark),
                        _ => None,
                    })
                    .unwrap_or_else(|| settings.appearance_theme())
                {
                    AppearanceTheme::Light => false,
                    AppearanceTheme::Dark => true,
                    AppearanceTheme::Auto => system_dark,
                };
                okp_core::settings::ResolvedAppearance {
                    light_palette: okp_core::settings::ResolvedPalette::BeFeastLight,
                    dark_palette: okp_core::settings::ResolvedPalette::BeFeastDark,
                    active: if dark {
                        okp_core::settings::ResolvedPalette::BeFeastDark
                    } else {
                        okp_core::settings::ResolvedPalette::BeFeastLight
                    },
                }
            }
            okp_core::settings::AppearancePalette::Riviera => {
                okp_core::settings::ResolvedAppearance {
                    light_palette: okp_core::settings::ResolvedPalette::Riviera,
                    dark_palette: okp_core::settings::ResolvedPalette::Scope,
                    active: okp_core::settings::ResolvedPalette::Riviera,
                }
            }
            okp_core::settings::AppearancePalette::AzureLight => {
                okp_core::settings::ResolvedAppearance {
                    light_palette: okp_core::settings::ResolvedPalette::AzureLight,
                    dark_palette: okp_core::settings::ResolvedPalette::Scope,
                    active: okp_core::settings::ResolvedPalette::AzureLight,
                }
            }
            okp_core::settings::AppearancePalette::Scope => {
                okp_core::settings::ResolvedAppearance {
                    light_palette: settings.appearance_light_palette(),
                    dark_palette: okp_core::settings::ResolvedPalette::Scope,
                    active: okp_core::settings::ResolvedPalette::Scope,
                }
            }
            okp_core::settings::AppearancePalette::Desktop
            | okp_core::settings::AppearancePalette::Auto => {
                settings.resolve_appearance(system_dark, desktop_dark)
            }
        };
    }
    let effective_dark = match settings_theme_override()
        .or_else(|| match env::var("OKP_IDLE_THEME").ok().as_deref() {
            Some("light") => Some(AppearanceTheme::Light),
            Some("dark") => Some(AppearanceTheme::Dark),
            _ => None,
        })
        .unwrap_or_else(|| settings.appearance_theme())
    {
        AppearanceTheme::Light => false,
        AppearanceTheme::Dark => true,
        AppearanceTheme::Auto => system_dark,
    };
    let resolved = settings.resolve_appearance(effective_dark, desktop_dark);
    if settings.appearance_palette() == okp_core::settings::AppearancePalette::BeFeast
        && let Some(theme_override) = settings_theme_override()
    {
        let dark = matches!(theme_override, AppearanceTheme::Dark);
        return okp_core::settings::ResolvedAppearance {
            light_palette: resolved.light_palette,
            dark_palette: resolved.dark_palette,
            active: if dark {
                resolved.dark_palette
            } else {
                resolved.light_palette
            },
        };
    }
    resolved
}

fn env_palette_override() -> Option<okp_core::settings::AppearancePalette> {
    let raw = env::var("OKP_PALETTE").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(okp_core::settings::AppearancePalette::from_setting(Some(
        trimmed,
    )))
}

pub(crate) fn apply_live_appearance_to_window(
    window: &gtk::Window,
    settings: &settings::SettingsStore,
) -> okp_core::settings::ResolvedAppearance {
    let resolved = resolve_live_appearance(settings);
    css::apply_palette_css(resolved);
    apply_dark_and_contrast_classes(window, resolved.is_dark());
    resolved
}

pub(crate) fn apply_appearance_everywhere(
    state: &Rc<RefCell<PlayerState>>,
    settings_window: Option<&gtk::Window>,
) -> okp_core::settings::ResolvedAppearance {
    let (resolved, refresh) = {
        let state = state.borrow();
        (
            resolve_live_appearance(&state.settings),
            state.appearance_refresh.clone(),
        )
    };
    css::apply_palette_css(resolved);
    if let Some(window) = settings_window {
        apply_dark_and_contrast_classes(window, resolved.is_dark());
    }
    if let Some(refresh) = refresh {
        refresh(resolved);
    }
    resolved
}

fn apply_dark_and_contrast_classes(window: &gtk::Window, dark: bool) {
    if dark {
        window.add_css_class("is-dark");
        window.remove_css_class("is-light");
    } else {
        window.remove_css_class("is-dark");
        window.add_css_class("is-light");
    }

    let high_contrast = env::var("GTK_THEME")
        .ok()
        .map(|name| name.to_ascii_lowercase().contains("highcontrast"))
        .unwrap_or(false)
        || gtk::Settings::default()
            .and_then(|settings| settings.gtk_theme_name())
            .map(|name| name.to_ascii_lowercase().contains("highcontrast"))
            .unwrap_or(false);
    if high_contrast {
        window.add_css_class("is-high-contrast");
    } else {
        window.remove_css_class("is-high-contrast");
    }
}

fn settings_theme_override() -> Option<AppearanceTheme> {
    match env::var("OKP_SETTINGS_COLOR_SCHEME")
        .ok()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "light" => Some(AppearanceTheme::Light),
        "dark" => Some(AppearanceTheme::Dark),
        _ => None,
    }
}

pub(crate) fn watch_system_settings_theme(window: &gtk::Window, state: Rc<RefCell<PlayerState>>) {
    if let Some(settings) = gtk::Settings::default() {
        let weak_window = window.downgrade();
        let color_state = Rc::clone(&state);
        settings.connect_gtk_application_prefer_dark_theme_notify(move |_| {
            if let Some(window) = weak_window.upgrade() {
                apply_appearance_everywhere(&color_state, Some(&window));
            }
        });

        let weak_window = window.downgrade();
        let theme_state = Rc::clone(&state);
        settings.connect_gtk_theme_name_notify(move |_| {
            if let Some(window) = weak_window.upgrade() {
                apply_appearance_everywhere(&theme_state, Some(&window));
            }
        });
    }
    let weak_window = window.downgrade();
    let desktop_state = Rc::clone(&state);
    crate::desktop_theme::on_change(move || {
        let Some(window) = weak_window.upgrade() else {
            return glib::ControlFlow::Break;
        };
        apply_appearance_everywhere(&desktop_state, Some(&window));
        glib::ControlFlow::Continue
    });
    ensure_portal_color_scheme_watcher(window, state);
}

/// What the desktop portal says about dark: yes, no, nothing, or one of the two below.
static PORTAL_DARK_SCHEME: std::sync::atomic::AtomicI8 =
    std::sync::atomic::AtomicI8::new(PORTAL_NOT_ASKED);
const PORTAL_NOT_ASKED: i8 = -2;
const PORTAL_ASKED: i8 = -3;
/// The portal answered only after a window was shown without it.
static PORTAL_WAS_LATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long the first window waits, so that it does not show in light first on a dark desktop. A
/// portal that runs answers in a few milliseconds, and one that has to be started was measured at
/// a tenth to less than half a second. One that does not come up answers after two minutes, and
/// one that hangs never does.
const PORTAL_WAIT: Duration = Duration::from_millis(500);

type ThemeListener = Box<dyn Fn() + Send + 'static>;
static THEME_LISTENERS: std::sync::Mutex<Vec<ThemeListener>> = std::sync::Mutex::new(Vec::new());

fn tell_theme_listeners() {
    if let Ok(listeners) = THEME_LISTENERS.lock() {
        for listener in listeners.iter() {
            listener();
        }
    }
}

/// The dark setting of the desktop portal. A thread asks once; the window waits [`PORTAL_WAIT`] at
/// most, and an answer that comes later reaches it as a change of the setting does.
fn portal_dark_scheme() -> Option<bool> {
    use std::sync::atomic::Ordering;
    let ask = PORTAL_DARK_SCHEME.compare_exchange(
        PORTAL_NOT_ASKED,
        PORTAL_ASKED,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    if ask.is_ok() {
        let (answer, answered) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("okp-portal-ask".to_owned())
            .spawn(move || {
                let encoded = match query_portal_color_scheme_once() {
                    Some(true) => 1,
                    Some(false) => 0,
                    None => -1,
                };
                // A change that was signalled meanwhile is newer.
                let _ = PORTAL_DARK_SCHEME.compare_exchange(
                    PORTAL_ASKED,
                    encoded,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                if answer.send(()).is_err() {
                    PORTAL_WAS_LATE.store(true, Ordering::Release);
                    tell_theme_listeners();
                }
            });
        let _ = answered.recv_timeout(PORTAL_WAIT);
        drop(answered); // before the look below: from here on the answer is a late one
    }
    match PORTAL_DARK_SCHEME.load(Ordering::Acquire) {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// Waits for the portal, without a limit: never on the thread of the window.
fn query_portal_color_scheme_once() -> Option<bool> {
    let conn = zbus::blocking::Connection::session().ok()?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "ReadOne",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .ok()?;
    let val: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    let code = u32::try_from(&val).ok()?;
    match code {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

fn gtk_or_portal_dark_theme() -> bool {
    if gtk::Settings::default()
        .map(|settings| settings.is_gtk_application_prefer_dark_theme())
        .unwrap_or(false)
    {
        return true;
    }
    if env::var_os("OKP_GTK_THEME_PREVIEW").is_some() {
        return false;
    }
    portal_dark_scheme().unwrap_or(false)
}

fn ensure_portal_color_scheme_watcher(window: &gtk::Window, state: Rc<RefCell<PlayerState>>) {
    static WATCHER: std::sync::Once = std::sync::Once::new();

    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    {
        let weak_window = window.downgrade();
        let weak_state = state;
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(win) = weak_window.upgrade() else {
                return glib::ControlFlow::Break;
            };
            while receiver.try_recv().is_ok() {
                apply_appearance_everywhere(&weak_state, Some(&win));
            }
            glib::ControlFlow::Continue
        });
    }

    WATCHER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("okp-portal-theme".to_owned())
            .spawn(move || {
                let Ok(conn) = zbus::blocking::Connection::session() else {
                    return;
                };
                let Ok(proxy) = zbus::blocking::Proxy::new(
                    &conn,
                    "org.freedesktop.portal.Desktop",
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                ) else {
                    return;
                };
                let Ok(iter) = proxy.receive_signal("SettingChanged") else {
                    return;
                };
                for msg in iter {
                    let Ok((ns, key, val)) = msg
                        .body()
                        .deserialize::<(String, String, zbus::zvariant::OwnedValue)>()
                    else {
                        continue;
                    };
                    if ns == "org.freedesktop.appearance" && key == "color-scheme" {
                        let code = u32::try_from(&val).unwrap_or(0);
                        let encoded = match code {
                            1 => 1,
                            2 => 0,
                            _ => -1,
                        };
                        PORTAL_DARK_SCHEME.store(encoded, std::sync::atomic::Ordering::Release);
                        tell_theme_listeners();
                    }
                }
            });
    });
    let first = sender.clone();
    if let Ok(mut listeners) = THEME_LISTENERS.lock() {
        listeners.push(Box::new(move || {
            let _ = sender.send(());
        }));
    }
    // The answer may have come after the window was given its colours and before this.
    if PORTAL_WAS_LATE.load(std::sync::atomic::Ordering::Acquire) {
        let _ = first.send(());
    }
}

pub(crate) fn normalized_settings_page(page: &str) -> Option<SettingsPage> {
    SettingsPage::from_id(page)
}

/// The tallest the Settings window may be on the monitor it opens on.
///
/// This is the work area, not the raw monitor rectangle: a panel or a dock has to stay
/// uncovered. It is the same rectangle every companion window is placed inside, resolved
/// once so the cap and the placement cannot drift apart.
pub(crate) fn settings_window_height_cap(parent: &impl IsA<gtk::Window>) -> i32 {
    companion_window_work_area(parent).height.max(1)
}

/// The usable height of a monitor: its own height less the room a panel or a dock takes.
///
/// One definition, because the cap on how tall Settings may grow and the rectangle every
/// companion window is placed inside have to mean the same thing.
pub(crate) fn settings_window_height_cap_for_monitor(monitor_height: i32) -> i32 {
    monitor_height
        .saturating_sub(COMPANION_WORK_AREA_MARGIN)
        .max(1)
}

/// Session state behind the content-driven Settings height.
///
/// The window is opened by [`build_companion_window`] before any page exists, so its first
/// size can only be a guess. Once the page is built its natural height is known, and the
/// window takes it - within the work area, never below what this session already showed,
/// and never against the reader: the moment the window is resized by hand the shell stops
/// sizing it at all, because a height the reader chose outranks a height a page wants.
pub(crate) struct SettingsAutoHeight {
    window: glib::WeakRef<gtk::Window>,
    content: gtk::Widget,
    caps: SettingsBodyCaps,
    /// The cap resolved when the window opened. Only a fallback: the monitor a window is on
    /// can change while it is open, so each fit re-reads the work area it is actually on.
    opening_work_area_height: i32,
    applied: Cell<window_fit::WindowSize>,
    /// The tallest height a fit has actually presented this session, zero until the first.
    ///
    /// Not inferred from `applied`: before any page exists that holds the policy's guess,
    /// which was never on screen and must not act as the floor of the first fit (#719).
    shown_height: Cell<companion_window_core::CompanionShownHeight>,
    taken_over: Cell<bool>,
}

/// Everything inside the window that carries a copy of "how tall a body may be".
///
/// Each scroller stops reporting a natural height once it reaches its own cap, so a window
/// that moves to a taller monitor has to raise these before it measures anything - otherwise
/// the new room exists only in the window and the page still says it needs no more than the
/// old monitor allowed.
pub(crate) struct SettingsBodyCaps {
    stack: gtk::Stack,
    rail_frame: gtk::ScrolledWindow,
    max_body_height: Rc<Cell<i32>>,
}

impl SettingsBodyCaps {
    /// Raise or lower every body cap to the room a window of `window_height` leaves.
    fn apply(&self, work_area_height: i32) {
        let body = (work_area_height - SETTINGS_TITLEBAR_HEIGHT).max(1);
        if self.max_body_height.replace(body) == body {
            return;
        }
        self.rail_frame.set_max_content_height(body);
        let mut child = self.stack.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            if let Ok(scroller) = current.downcast::<gtk::ScrolledWindow>() {
                scroller.set_max_content_height(body);
            }
        }
    }
}

impl SettingsAutoHeight {
    fn connect(
        window: &gtk::Window,
        content: &impl IsA<gtk::Widget>,
        caps: SettingsBodyCaps,
        work_area_height: i32,
    ) -> Rc<Self> {
        let auto = Rc::new(Self {
            window: window.downgrade(),
            content: content.clone().upcast(),
            caps,
            opening_work_area_height: work_area_height,
            applied: Cell::new(window_fit::WindowSize {
                width: window.default_width(),
                height: window.default_height(),
            }),
            shown_height: Cell::new(Default::default()),
            taken_over: Cell::new(false),
        });

        // Two ways a height can stop being the shell's. GTK republishes the default height
        // when the size request changes, and the allocation moves when a compositor honours
        // a resize the shell never asked for; the mapped allocation is checked at every fit
        // as well, because the drag handles of this captionless window go through the
        // compositor and need not touch the request property at all.
        let watched_height = Rc::clone(&auto);
        window.connect_default_height_notify(move |window| {
            watched_height.observe_window(window);
        });
        let watched_width = Rc::clone(&auto);
        window.connect_default_width_notify(move |window| {
            watched_width.observe_window(window);
        });
        auto
    }

    /// Record the size the window is requesting, from either dimension's notification.
    fn observe_window(&self, window: &gtk::Window) {
        self.observe(window_fit::WindowSize {
            width: window.default_width(),
            height: window.default_height(),
        });
    }

    /// Record a size the window has, and stop sizing it if the shell did not ask for it.
    fn observe(&self, size: window_fit::WindowSize) {
        if companion_window_core::companion_size_taken_over(self.applied.get(), size) {
            self.taken_over.set(true);
        }
    }

    /// Grow the window to the visible page, if nobody else has taken its height over.
    fn fit_to_content(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if let Some(size) = settings_window_size_override() {
            if size != self.applied.get() {
                self.applied.set(size);
                window.set_default_size(size.width, size.height);
            }
            return;
        }
        if window.is_mapped() {
            self.observe(window_fit::WindowSize {
                width: window.width(),
                height: window.height(),
            });
        }
        if self.taken_over.get() {
            return;
        }
        // The body caps come first: a page cannot ask for room its own scroller has already
        // capped away, so moving to a taller monitor has to reach them before measuring.
        let work_area_height = self.work_area_height(&window);
        self.caps.apply(work_area_height);
        // Keep whatever width the window was clamped to: a work area narrower than the
        // reference shell is the one case where widening to it would hang off the display,
        // and the page has to be measured at the width it will actually be laid out at.
        let applied = self.applied.get();
        let width = window.default_width().max(1);
        let (_, natural, _, _) = self.content.measure(gtk::Orientation::Vertical, width);
        let mut shown = self.shown_height.get();
        let height = shown.fit(CompanionWindowKind::Settings, natural, work_area_height);
        self.shown_height.set(shown);
        let size = window_fit::WindowSize { width, height };
        if size == applied {
            return;
        }
        self.applied.set(size);
        window.set_default_size(size.width, size.height);
    }

    /// The cap that applies right now: the work area of the monitor the window is on, which
    /// is not necessarily the one the parent player was on when it opened.
    fn work_area_height(&self, window: &gtk::Window) -> i32 {
        if window.surface().is_some() {
            return settings_window_height_cap(window);
        }
        self.opening_work_area_height
    }
}

fn settings_window_size_override() -> Option<window_fit::WindowSize> {
    let raw = env::var("OKP_SETTINGS_WINDOW_SIZE").ok()?;
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    let width = w.trim().parse::<i32>().ok()?;
    let height = h.trim().parse::<i32>().ok()?;
    if width >= 320 && height >= 240 {
        Some(window_fit::WindowSize { width, height })
    } else {
        None
    }
}

pub(crate) fn settings_scroller<T: IsA<gtk::Widget>>(
    child: &T,
    max_content_height: i32,
) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("okp-settings-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_min_content_width(0);
    scroller.set_max_content_width(-1);
    scroller.set_propagate_natural_width(false);
    scroller.set_max_content_height(max_content_height);
    scroller.set_propagate_natural_height(true);
    scroller.set_hexpand(true);
    scroller.set_vexpand(false);
    scroller.set_child(Some(child));
    scroller
}

pub(crate) fn settings_nav_rail_frame(
    rail: gtk::Box,
    max_content_height: i32,
) -> gtk::ScrolledWindow {
    let frame = gtk::ScrolledWindow::new();
    frame.add_css_class("okp-settings-rail-frame");
    frame.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    frame.set_min_content_width(SETTINGS_RAIL_WIDTH);
    frame.set_max_content_width(SETTINGS_RAIL_WIDTH);
    // The rail keeps its width; the page takes whatever the window has beyond it. (The
    // search field inside asks to expand, which would otherwise split the extra width.)
    frame.set_hexpand(false);
    frame.set_propagate_natural_width(false);
    frame.set_max_content_height(max_content_height);
    frame.set_propagate_natural_height(true);
    frame.set_child(Some(&rail));
    frame
}

pub(crate) type SettingsNavButtons = Rc<RefCell<Vec<(SettingsPage, gtk::Button)>>>;

pub(crate) fn settings_nav_rail(
    stack: &gtk::Stack,
    selected_page: SettingsPage,
    page_builder: Rc<SettingsPageBuilder>,
) -> (gtk::Box, gtk::SearchEntry, SettingsNavButtons) {
    let rail = gtk::Box::new(gtk::Orientation::Vertical, 2);
    rail.add_css_class("okp-settings-rail");
    rail.set_size_request(SETTINGS_RAIL_WIDTH, -1);

    let buttons = Rc::new(RefCell::new(Vec::<(SettingsPage, gtk::Button)>::new()));

    let search = chrome_search_entry();
    search.add_css_class("okp-settings-search");
    // Width only. The height is the one the Windows Border computes - its padding plus the
    // single row of content inside it - rather than a constant, which can only ever hold the
    // box open taller than what it contains.
    search.set_size_request(171, -1);
    search.set_placeholder_text(Some("Search settings"));
    search.update_property(&[gtk::accessible::Property::Label("Search settings")]);
    rail.append(&search);

    let search_result = gtk::Button::new();
    search_result.add_css_class("okp-settings-search-result");
    search_result.set_has_frame(false);
    search_result.set_visible(false);
    let result_content = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let result_label = gtk::Label::new(None);
    result_label.add_css_class("okp-settings-search-result-label");
    result_label.set_xalign(0.0);
    result_label.set_ellipsize(pango::EllipsizeMode::End);
    result_content.append(&result_label);
    let result_page = gtk::Label::new(None);
    result_page.add_css_class("okp-settings-search-result-page");
    result_page.set_xalign(0.0);
    result_content.append(&result_page);
    search_result.set_child(Some(&result_content));
    rail.append(&search_result);

    let active_result = Rc::new(Cell::new(None::<SettingsPage>));
    let result_active = Rc::clone(&active_result);
    let result_label_changed = result_label.clone();
    let result_page_changed = result_page.clone();
    let result_button_changed = search_result.clone();
    search.connect_search_changed(move |entry| {
        let result = search_settings(entry.text().as_str()).into_iter().next();
        result_active.set(result.map(|result| result.page));
        if let Some(result) = result {
            result_label_changed.set_text(result.label);
            result_page_changed.set_text(result.page.title());
            result_button_changed.update_property(&[gtk::accessible::Property::Label(&format!(
                "{} — {}",
                result.label,
                result.page.title()
            ))]);
            result_button_changed.set_visible(true);
        } else {
            result_button_changed.set_visible(false);
        }
    });

    let activate_stack = stack.clone();
    let activate_buttons = Rc::clone(&buttons);
    let activate_result = Rc::clone(&active_result);
    let activate_search = search.clone();
    let activate_builder = Rc::clone(&page_builder);
    search.connect_activate(move |_| {
        if let Some(page) = activate_result.get() {
            navigate_settings_page(page, &activate_stack, &activate_buttons, &activate_builder);
            activate_search.set_text("");
        }
    });

    let click_stack = stack.clone();
    let click_buttons = Rc::clone(&buttons);
    let click_result = Rc::clone(&active_result);
    let click_search = search.clone();
    let click_builder = Rc::clone(&page_builder);
    search_result.connect_clicked(move |_| {
        if let Some(page) = click_result.get() {
            navigate_settings_page(page, &click_stack, &click_buttons, &click_builder);
            click_search.set_text("");
        }
    });

    for page in SETTINGS_RAIL_ORDER {
        let row = settings_nav_row(
            page.title(),
            settings_nav_icon_for_page(page),
            page == selected_page,
        );
        connect_settings_nav_row(&row, page, stack, &buttons, &page_builder);
        buttons.borrow_mut().push((page, row.clone()));
        rail.append(&row);
    }

    let about = settings_nav_row(
        SettingsPage::About.title(),
        SettingsNavIcon::About,
        selected_page == SettingsPage::About,
    );
    connect_settings_nav_row(&about, SettingsPage::About, stack, &buttons, &page_builder);
    buttons
        .borrow_mut()
        .push((SettingsPage::About, about.clone()));
    append_settings_footer_band(&rail, &about, SettingsFooterSite::Rail);

    // The picker of a narrow window and a deep link change the page too; the rail marks
    // the page that is showing, whoever opened it.
    let follow_buttons = Rc::clone(&buttons);
    stack.connect_visible_child_name_notify(move |stack| {
        let Some(name) = stack.visible_child_name() else {
            return;
        };
        for (row_page, row) in follow_buttons.borrow().iter() {
            if row_page.id() == name.as_str() {
                row.add_css_class("is-selected");
            } else {
                row.remove_css_class("is-selected");
            }
        }
    });

    (rail, search, buttons)
}

fn focus_settings_navigation(
    window: &gtk::Window,
    stack: &gtk::Stack,
    rail_frame: &gtk::ScrolledWindow,
    nav_buttons: &SettingsNavButtons,
    picker: &gtk::Box,
) {
    if rail_frame.is_visible() {
        let active_name = stack.visible_child_name();
        let buttons = nav_buttons.borrow();
        let target = active_name
            .as_deref()
            .and_then(|name| {
                buttons
                    .iter()
                    .find(|(page, _)| page.id() == name)
                    .map(|(_, button)| button.clone())
            })
            .or_else(|| buttons.first().map(|(_, button)| button.clone()));
        drop(buttons);
        if let Some(button) = target {
            gtk::prelude::GtkWindowExt::set_focus(window, Some(&button));
            let _ = button.grab_focus();
            return;
        }
    }
    if picker.is_visible() {
        let _ = picker.child_focus(gtk::DirectionType::TabForward);
    }
}

/// Below this width the navigation rail folds into a page picker above the page, as an
/// Adwaita preferences window folds below 600 px. It is the reference shell's own width:
/// the rail and the page column are laid out for exactly that much, and the policy never
/// lets the window be narrower unless the work area is. So the two columns show whenever
/// they fit, and a display the reference shell does not fit on (a 640 px wide one, a narrow
/// tile) gets the one-column layout instead of a window clipped off its right edge (#719).
pub(crate) const SETTINGS_RAIL_FOLD_WIDTH: i32 = SETTINGS_REFERENCE_WIDTH;

pub(crate) fn settings_rail_folds(window_width: i32) -> bool {
    window_width > 0 && window_width < SETTINGS_RAIL_FOLD_WIDTH
}

/// Show the rail or the picker for the width the compositor gives the window.
fn connect_settings_rail_fold(
    window: &gtk::Window,
    rail_frame: &gtk::ScrolledWindow,
    picker: &gtk::Box,
    stack: &gtk::Stack,
) {
    let apply = {
        let window = window.downgrade();
        let rail_frame = rail_frame.downgrade();
        let picker = picker.downgrade();
        let stack = stack.downgrade();
        move |width: i32| {
            let (Some(window), Some(rail_frame), Some(picker), Some(stack)) = (
                window.upgrade(),
                rail_frame.upgrade(),
                picker.upgrade(),
                stack.upgrade(),
            ) else {
                return;
            };
            let folds = settings_rail_folds(width);
            rail_frame.set_visible(!folds);
            picker.set_visible(folds);
            if folds {
                window.add_css_class("is-narrow");
            } else {
                window.remove_css_class("is-narrow");
            }
            reflow_settings_rows(stack.upcast_ref(), folds);
        }
    };
    apply(window.default_width());
    // Pages are built when first opened: a page opened in a narrow window reflows too.
    let page_window = window.downgrade();
    stack.connect_visible_child_notify(move |stack| {
        if let (Some(window), Some(page)) = (page_window.upgrade(), stack.visible_child()) {
            reflow_settings_rows(&page, window.has_css_class("is-narrow"));
        }
    });
    let on_width = apply.clone();
    window.connect_default_width_notify(move |window| on_width(window.default_width()));
    window.connect_realize(move |window| {
        let Some(surface) = window.surface() else {
            return;
        };
        let last = Cell::new(-1);
        let apply = apply.clone();
        surface.connect_layout(move |_, width, _| {
            if last.replace(width) != width {
                let apply = apply.clone();
                glib::idle_add_local_once(move || apply(width));
            }
        });
    });
}

/// Whether a row of a Settings page stacks its parts in a narrow window. A label with a
/// value and its controls beside it (Delay · 0 ms · -50 / +50 / Reset), or a row of
/// action buttons, needs more than a 440 px column has; one above the other it fits. A
/// label with a single control beside it (a switch, a button) keeps its row.
pub(crate) fn settings_row_stacks_when_narrow(classes: &[&str], children: usize) -> bool {
    if classes.contains(&"okp-settings-action-row") {
        return children >= 2;
    }
    (classes.contains(&"okp-settings-row") || classes.contains(&"okp-shortcut-row"))
        && children >= 3
}

fn reflow_settings_rows(root: &gtk::Widget, narrow: bool) {
    if let Some(row) = root.downcast_ref::<gtk::Box>() {
        let classes = row.css_classes();
        let classes: Vec<&str> = classes.iter().map(|class| class.as_str()).collect();
        let mut children = 0;
        let mut child = row.first_child();
        while let Some(current) = child {
            children += 1;
            child = current.next_sibling();
        }
        let stacked = row.has_css_class("okp-settings-row-stacked");
        if narrow && !stacked && settings_row_stacks_when_narrow(&classes, children) {
            row.set_orientation(gtk::Orientation::Vertical);
            row.add_css_class("okp-settings-row-stacked");
        } else if !narrow && stacked {
            row.set_orientation(gtk::Orientation::Horizontal);
            row.remove_css_class("okp-settings-row-stacked");
        }
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        reflow_settings_rows(&current, narrow);
    }
}

/// The narrow window's navigation: one menu button naming the open page, its menu the
/// rail's pages in the rail's order.
pub(crate) fn settings_page_picker(
    stack: &gtk::Stack,
    selected_page: SettingsPage,
    page_builder: Rc<SettingsPageBuilder>,
) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.add_css_class("okp-settings-picker-bar");

    let label = gtk::Label::new(Some(selected_page.title()));
    label.add_css_class("okp-settings-picker-label");
    label.set_xalign(0.0);
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    face.append(&label);
    let chevron = gtk::Image::from_icon_name("okp-pan-down-symbolic");
    chevron.set_pixel_size(12);
    face.append(&chevron);
    let picker = gtk::MenuButton::new();
    picker.add_css_class("okp-settings-picker");
    picker.set_has_frame(false);
    picker.set_child(Some(&face));
    picker.set_tooltip_text(Some("Settings pages"));
    picker.update_property(&[gtk::accessible::Property::Label("Settings pages")]);

    let popover = gtk::Popover::new();
    popover.add_css_class("okp-browse-popover");
    popover.set_has_arrow(false);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    list.add_css_class("okp-topbar-menu");
    let checks = Rc::new(RefCell::new(Vec::<(SettingsPage, gtk::Image)>::new()));
    let pages = SETTINGS_RAIL_ORDER
        .into_iter()
        .chain(std::iter::once(SettingsPage::About));
    for page in pages {
        if page == SettingsPage::About {
            list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        let (row, check) = crate::top_bar::menu_row(page.title(), "", true);
        check.set_opacity(if page == selected_page { 1.0 } else { 0.0 });
        checks.borrow_mut().push((page, check));
        let row_stack = stack.clone();
        let row_builder = Rc::clone(&page_builder);
        let row_picker = picker.downgrade();
        row.connect_clicked(move |_| {
            row_builder.ensure_page(&row_stack, page);
            row_stack.set_visible_child_name(page.id());
            if let Some(picker) = row_picker.upgrade() {
                picker.popdown();
            }
        });
        list.append(&row);
    }
    popover.set_child(Some(&list));
    picker.set_popover(Some(&popover));
    bar.append(&picker);

    // Whatever opens a page (the rail, search, a deep link) renames the picker.
    stack.connect_visible_child_name_notify(move |stack| {
        let Some(page) = stack
            .visible_child_name()
            .and_then(|name| normalized_settings_page(name.as_str()))
        else {
            return;
        };
        label.set_text(page.title());
        for (row_page, check) in checks.borrow().iter() {
            check.set_opacity(if *row_page == page { 1.0 } else { 0.0 });
        }
    });
    bar
}

pub(crate) fn connect_settings_search_shortcut(window: &gtk::Window, search: &gtk::SearchEntry) {
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let search = search.clone();
    controller.connect_key_pressed(move |controller, key, keycode, modifiers| {
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK)
            && key_press(controller, key, keycode, modifiers).key() == Some("f")
        {
            search.grab_focus();
            search.select_region(0, -1);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(controller);
}

pub(crate) fn settings_nav_icon_for_page(page: SettingsPage) -> SettingsNavIcon {
    match page {
        SettingsPage::Appearance => SettingsNavIcon::Appearance,
        SettingsPage::Playback => SettingsNavIcon::Playback,
        SettingsPage::Subtitles => SettingsNavIcon::Subtitles,
        SettingsPage::Video => SettingsNavIcon::Video,
        SettingsPage::Audio => SettingsNavIcon::Audio,
        SettingsPage::Shortcuts => SettingsNavIcon::Shortcuts,
        SettingsPage::Integration => SettingsNavIcon::Integration,
        SettingsPage::Updates => SettingsNavIcon::Updates,
        SettingsPage::Advanced => SettingsNavIcon::Advanced,
        SettingsPage::About => SettingsNavIcon::About,
    }
}

pub(crate) fn settings_window_controls(window: &gtk::Window) -> gtk::Box {
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    controls.add_css_class("okp-settings-window-controls");
    controls.set_halign(gtk::Align::End);
    controls.set_valign(gtk::Align::Start);

    let minimize = settings_window_control(WindowControlKind::Minimize, "Minimize");
    let minimize_window = window.clone();
    minimize.connect_clicked(move |_| minimize_window.minimize());
    controls.append(&minimize);

    let maximize = settings_window_control(WindowControlKind::Maximize, "Maximize");
    sync_settings_maximize_icon(&maximize, window);
    let maximize_window = window.clone();
    let maximize_button = maximize.clone();
    maximize.connect_clicked(move |_| {
        if maximize_window.is_maximized() {
            maximize_window.unmaximize();
        } else {
            maximize_window.maximize();
        }
        sync_settings_maximize_icon(&maximize_button, &maximize_window);
    });
    let notify_button = maximize.clone();
    window.connect_maximized_notify(move |window| {
        sync_settings_maximize_icon(&notify_button, window);
    });
    controls.append(&maximize);

    let close = settings_window_control(WindowControlKind::Close, "Close");
    close.add_css_class("okp-settings-window-close");
    let close_window = window.clone();
    close.connect_clicked(move |_| close_window.close());
    controls.append(&close);

    controls
}

pub(crate) fn settings_window_control(kind: WindowControlKind, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-settings-window-control");
    button.set_has_frame(false);
    button.set_tooltip_text(Some(tooltip));

    let glyph = window_control_icon(kind, "okp-settings-window-control-glyph");
    button.set_child(Some(&glyph));
    button
}

pub(crate) fn sync_settings_maximize_icon(button: &gtk::Button, window: &gtk::Window) {
    if window.is_maximized() {
        set_settings_window_control_kind(button, WindowControlKind::Restore);
        button.set_tooltip_text(Some("Restore"));
    } else {
        set_settings_window_control_kind(button, WindowControlKind::Maximize);
        button.set_tooltip_text(Some("Maximize"));
    }
}

pub(crate) fn window_control_icon(kind: WindowControlKind, css_class: &str) -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.add_css_class(css_class);
    icon.set_size_request(10, 10);
    icon.set_draw_func(move |area, cr, width, height| {
        draw_window_control_icon(area, cr, width, height, kind);
    });
    icon
}

pub(crate) fn set_settings_window_control_kind(button: &gtk::Button, kind: WindowControlKind) {
    if let Some(icon) = button.child().and_downcast::<gtk::DrawingArea>() {
        icon.set_draw_func(move |area, cr, width, height| {
            draw_window_control_icon(area, cr, width, height, kind);
        });
        icon.queue_draw();
    }
}

pub(crate) fn draw_window_control_icon(
    area: &gtk::DrawingArea,
    cr: &cairo::Context,
    width: i32,
    height: i32,
    kind: WindowControlKind,
) {
    let color = area.color();
    let _ = cr.save();
    cr.translate(
        ((width as f64) - 10.0) / 2.0,
        ((height as f64) - 10.0) / 2.0,
    );
    cr.set_source_rgba(
        color.red().into(),
        color.green().into(),
        color.blue().into(),
        color.alpha().into(),
    );
    cr.set_line_width(1.4);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    match kind {
        WindowControlKind::Minimize => {
            cr.move_to(1.5, 5.2);
            cr.line_to(8.5, 5.2);
            let _ = cr.stroke();
        }
        WindowControlKind::Maximize => {
            cr.rectangle(1.5, 1.5, 7.0, 7.0);
            let _ = cr.stroke();
        }
        WindowControlKind::Restore => {
            cr.rectangle(2.8, 1.5, 5.7, 5.7);
            let _ = cr.stroke();
            cr.move_to(1.5, 3.0);
            cr.line_to(1.5, 8.5);
            cr.line_to(7.0, 8.5);
            let _ = cr.stroke();
        }
        WindowControlKind::Close => {
            cr.move_to(2.0, 2.0);
            cr.line_to(8.0, 8.0);
            cr.move_to(8.0, 2.0);
            cr.line_to(2.0, 8.0);
            let _ = cr.stroke();
        }
    }

    let _ = cr.restore();
}

pub(crate) fn settings_nav_row(label: &str, icon: SettingsNavIcon, selected: bool) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-settings-nav-row");
    button.set_has_frame(false);
    button.set_size_request(171, SETTINGS_NAV_ROW_HEIGHT);
    if selected {
        button.add_css_class("is-selected");
    }

    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.set_halign(gtk::Align::Fill);
    content.append(&settings_nav_icon(icon));
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.0);
    text.set_hexpand(true);
    content.append(&text);
    button.set_child(Some(&content));
    button
}

pub(crate) fn settings_nav_icon(icon: SettingsNavIcon) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.add_css_class("okp-settings-nav-icon");
    area.set_size_request(16, 16);
    area.set_draw_func(move |area, cr, width, height| {
        draw_settings_nav_icon(area, cr, width, height, icon);
    });
    area
}

pub(crate) fn draw_settings_nav_icon(
    area: &gtk::DrawingArea,
    cr: &cairo::Context,
    width: i32,
    height: i32,
    icon: SettingsNavIcon,
) {
    let color = area.color();
    let scale = f64::min(width as f64, height as f64) / 16.0;
    let _ = cr.save();
    cr.translate(
        ((width as f64) - (16.0 * scale)) / 2.0,
        ((height as f64) - (16.0 * scale)) / 2.0,
    );
    cr.scale(scale, scale);
    cr.set_source_rgba(
        color.red().into(),
        color.green().into(),
        color.blue().into(),
        color.alpha().into(),
    );
    cr.set_line_width(1.25);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    match icon {
        SettingsNavIcon::Appearance => {
            cr.arc(8.0, 8.0, 3.0, 0.0, std::f64::consts::TAU);
            let _ = cr.stroke();
            for index in 0..8 {
                let angle = (index as f64) * std::f64::consts::FRAC_PI_4;
                cr.move_to(8.0 + angle.cos() * 5.2, 8.0 + angle.sin() * 5.2);
                cr.line_to(8.0 + angle.cos() * 6.7, 8.0 + angle.sin() * 6.7);
            }
            let _ = cr.stroke();
        }
        SettingsNavIcon::Playback => {
            cr.move_to(5.25, 3.35);
            cr.line_to(12.3, 8.0);
            cr.line_to(5.25, 12.65);
            cr.close_path();
            let _ = cr.stroke();
        }
        SettingsNavIcon::Subtitles => {
            cairo_rounded_rect(cr, 2.5, 4.0, 11.0, 8.0, 1.2);
            let _ = cr.stroke();
            cr.move_to(5.0, 8.8);
            cr.line_to(7.3, 8.8);
            cr.move_to(8.7, 8.8);
            cr.line_to(11.0, 8.8);
            cr.move_to(5.0, 10.7);
            cr.line_to(10.2, 10.7);
            let _ = cr.stroke();
        }
        SettingsNavIcon::Video => {
            cairo_rounded_rect(cr, 2.5, 3.5, 11.0, 8.2, 1.1);
            let _ = cr.stroke();
            cr.move_to(8.0, 11.7);
            cr.line_to(8.0, 13.2);
            cr.move_to(5.7, 13.2);
            cr.line_to(10.3, 13.2);
            let _ = cr.stroke();
        }
        SettingsNavIcon::Audio => {
            cr.move_to(2.6, 6.2);
            cr.line_to(5.0, 6.2);
            cr.line_to(8.6, 3.7);
            cr.line_to(8.6, 12.3);
            cr.line_to(5.0, 9.8);
            cr.line_to(2.6, 9.8);
            cr.close_path();
            let _ = cr.stroke();
            cr.arc(8.7, 8.0, 3.3, -0.72, 0.72);
            let _ = cr.stroke();
            cr.arc(8.7, 8.0, 5.1, -0.62, 0.62);
            let _ = cr.stroke();
        }
        SettingsNavIcon::Shortcuts => {
            cairo_rounded_rect(cr, 2.2, 4.1, 11.6, 7.8, 1.1);
            let _ = cr.stroke();
            for y in [6.7, 9.2] {
                for x in [4.5, 6.8, 9.1, 11.4] {
                    cairo_rounded_rect(cr, x - 0.45, y - 0.35, 0.9, 0.7, 0.2);
                    let _ = cr.fill();
                }
            }
        }
        SettingsNavIcon::Integration => {
            let _ = cr.save();
            cr.translate(8.0, 8.0);
            cr.rotate(-std::f64::consts::FRAC_PI_4);
            cairo_rounded_rect(cr, -6.0, -2.2, 7.3, 4.4, 2.2);
            let _ = cr.stroke();
            cairo_rounded_rect(cr, -1.3, -2.2, 7.3, 4.4, 2.2);
            let _ = cr.stroke();
            let _ = cr.restore();
        }
        SettingsNavIcon::Updates => {
            cr.move_to(8.0, 2.3);
            cr.line_to(8.0, 9.1);
            cr.move_to(5.2, 6.4);
            cr.line_to(8.0, 9.2);
            cr.line_to(10.8, 6.4);
            let _ = cr.stroke();
            cairo_rounded_rect(cr, 2.5, 10.5, 11.0, 3.0, 1.0);
            let _ = cr.stroke();
        }
        SettingsNavIcon::Advanced => {
            cr.move_to(6.6, 2.6);
            cr.curve_to(4.6, 2.6, 5.2, 5.2, 4.0, 6.2);
            cr.curve_to(3.4, 6.8, 3.4, 7.2, 4.0, 7.8);
            cr.curve_to(5.2, 8.8, 4.6, 13.4, 6.6, 13.4);
            cr.move_to(9.4, 2.6);
            cr.curve_to(11.4, 2.6, 10.8, 5.2, 12.0, 6.2);
            cr.curve_to(12.6, 6.8, 12.6, 7.2, 12.0, 7.8);
            cr.curve_to(10.8, 8.8, 11.4, 13.4, 9.4, 13.4);
            let _ = cr.stroke();
        }
        SettingsNavIcon::About => {
            cr.arc(8.0, 8.0, 5.8, 0.0, std::f64::consts::TAU);
            let _ = cr.stroke();
            cr.arc(8.0, 5.2, 0.55, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.move_to(8.0, 7.4);
            cr.line_to(8.0, 11.0);
            let _ = cr.stroke();
        }
    }

    let _ = cr.restore();
}

pub(crate) fn cairo_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let right = x + w;
    let bottom = y + h;
    cr.new_sub_path();
    cr.arc(right - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(right - r, bottom - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(
        x + r,
        bottom - r,
        r,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + r,
        y + r,
        r,
        std::f64::consts::PI,
        std::f64::consts::PI * 1.5,
    );
    cr.close_path();
}

pub(crate) fn connect_settings_nav_row(
    button: &gtk::Button,
    page: SettingsPage,
    stack: &gtk::Stack,
    buttons: &Rc<RefCell<Vec<(SettingsPage, gtk::Button)>>>,
    page_builder: &Rc<SettingsPageBuilder>,
) {
    let stack = stack.clone();
    let buttons = Rc::clone(buttons);
    let page_builder = Rc::clone(page_builder);
    button.connect_clicked(move |_| {
        navigate_settings_page(page, &stack, &buttons, &page_builder);
    });
}

pub(crate) fn navigate_settings_page(
    page: SettingsPage,
    stack: &gtk::Stack,
    buttons: &Rc<RefCell<Vec<(SettingsPage, gtk::Button)>>>,
    page_builder: &SettingsPageBuilder,
) {
    page_builder.ensure_page(stack, page);
    stack.set_visible_child_name(page.id());
    for (row_page, row) in buttons.borrow().iter() {
        if *row_page == page {
            row.add_css_class("is-selected");
        } else {
            row.remove_css_class("is-selected");
        }
    }
}

/// The surfaces the Settings geometry record publishes, by the CSS class that marks them.
///
/// Nothing here is decorative: these are exactly the rectangles the layout promises to keep
/// on one grid, so a harness can subtract them instead of comparing screenshots by eye.
const SETTINGS_GEOMETRY_PROBES: &[(&str, &str)] = &[
    (settings_geometry::RAIL_RULE_PLANE, "okp-settings-rail-rule"),
    (
        settings_geometry::CONTENT_RULE_PLANE,
        "okp-settings-page-rule",
    ),
    (
        settings_geometry::FOOTER_ACTION_PLANE,
        "okp-about-copy-button",
    ),
    (
        settings_geometry::FOOTER_LINKS_PLANE,
        "okp-about-footer-links",
    ),
    (settings_geometry::CONTENT_COLUMN_PLANE, "okp-about-sheet"),
];

/// Publish the Settings window's own rectangles under `OKP_DEBUG_INTERACTIONS`.
///
/// Same stream, same grammar and same change-detector shape as the player geometry
/// diagnostic (#690); a separate `part` namespace because this is a different toplevel and
/// a harness must never mistake one window's rectangle for the other's.
pub(crate) fn connect_settings_geometry_diagnostics(window: &gtk::Window, stack: &gtk::Stack) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_none() {
        return;
    }

    let weak_window = window.downgrade();
    let stack = stack.clone();
    let previous: RefCell<Option<settings_geometry::SettingsGeometry>> = RefCell::new(None);
    let seq = Cell::new(0u64);
    glib::timeout_add_local(SETTINGS_GEOMETRY_SAMPLE_INTERVAL, move || {
        let Some(window) = weak_window.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let Some(current) = settings_geometry_snapshot(&window, &stack) else {
            return glib::ControlFlow::Continue;
        };
        let mut previous = previous.borrow_mut();
        if previous.as_ref() == Some(&current) {
            return glib::ControlFlow::Continue;
        }
        let next = seq.get().wrapping_add(1);
        seq.set(next);
        for line in current.record(next) {
            eprintln!("{line}");
        }
        *previous = Some(current);
        glib::ControlFlow::Continue
    });
}

fn settings_geometry_snapshot(
    window: &gtk::Window,
    stack: &gtk::Stack,
) -> Option<settings_geometry::SettingsGeometry> {
    if !window.is_mapped() {
        return None;
    }
    // Per snapshot, from the monitor the window is on now: the same call the height fit
    // makes, so `work-area-h` is the cap the window was actually fitted to (#719).
    let work_area_height = settings_window_height_cap(window);
    let width = f64::from(window.width());
    let height = f64::from(window.height());
    if width <= 0.0 || height <= 0.0 {
        return None;
    }

    let root = window.clone().upcast::<gtk::Widget>();
    let mut planes: Vec<geometry::Plane> = SETTINGS_GEOMETRY_PROBES
        .iter()
        .filter_map(|(name, css_class)| {
            let widget = descendant_with_css_class(&root, css_class)?;
            let bounds = widget.compute_bounds(window)?;
            Some(geometry::Plane::new(
                *name,
                geometry::Rect::new(
                    bounds.x().into(),
                    bounds.y().into(),
                    bounds.width().into(),
                    bounds.height().into(),
                ),
                widget.can_target(),
            ))
        })
        .collect();
    planes.extend(settings_rail_search_planes(&root, window));

    Some(settings_geometry::SettingsGeometry {
        page: stack
            .visible_child_name()
            .map(|name| name.to_string())
            .unwrap_or_else(|| "unknown".to_owned()),
        client: geometry::Rect::new(0.0, 0.0, width, height),
        work_area_height: f64::from(work_area_height),
        content_overflow: settings_content_overflow(stack),
        planes,
    })
}

/// The rail search entry and the two nodes inside it whose spacing #751 set (#753): the
/// leading magnifier and where the query begins. The query plane starts at the text's
/// cursor position 0 rather than at the GtkText border box, because the 2 px that close the
/// gap to the Windows 8 are the text node's own padding and live inside that box.
fn settings_rail_search_planes(root: &gtk::Widget, window: &gtk::Window) -> Vec<geometry::Plane> {
    let Some(entry) = descendant_with_css_class(root, "okp-settings-search") else {
        return Vec::new();
    };
    let plane = |name: &'static str, widget: &gtk::Widget, left: Option<f32>| {
        let bounds = widget.compute_bounds(window)?;
        let x = left.unwrap_or(bounds.x());
        let right = bounds.x() + bounds.width();
        Some(geometry::Plane::new(
            name,
            geometry::Rect::new(
                x.into(),
                bounds.y().into(),
                f64::from((right - x).max(0.0)),
                bounds.height().into(),
            ),
            widget.can_target(),
        ))
    };
    let mut planes: Vec<geometry::Plane> = plane(
        settings_geometry::RAIL_SEARCH_PLANE,
        entry.upcast_ref(),
        None,
    )
    .into_iter()
    .collect();
    let mut icon_seen = false;
    let mut child = entry.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        if !icon_seen && current.is_visible() && current.css_name() == "image" {
            icon_seen = true;
            planes.extend(plane(
                settings_geometry::RAIL_SEARCH_ICON_PLANE,
                &current,
                None,
            ));
        } else if let Some(text) = current.downcast_ref::<gtk::Text>() {
            // Cursor extents are in the text's own coordinates, which start at its content
            // box, so the point is mapped rather than added to the border box's origin.
            let (cursor, _) = text.compute_cursor_extents(0);
            let start = text
                .compute_point(window, &gtk::graphene::Point::new(cursor.x(), cursor.y()))
                .map(|point| point.x());
            if start.is_some() {
                planes.extend(plane(
                    settings_geometry::RAIL_SEARCH_QUERY_PLANE,
                    &current,
                    start,
                ));
            }
        }
    }
    planes
}

/// How much of the visible page is out of view. Zero is the whole promise of #711: the
/// window opens at the height the page wants, so nothing has to be scrolled to.
fn settings_content_overflow(stack: &gtk::Stack) -> f64 {
    stack
        .visible_child()
        .and_downcast::<gtk::ScrolledWindow>()
        .map(|scroller| {
            let adjustment = scroller.vadjustment();
            (adjustment.upper() - adjustment.page_size()).max(0.0)
        })
        .unwrap_or(0.0)
}

/// The first descendant of `root` carrying `css_class`, in on-screen order.
fn descendant_with_css_class(root: &gtk::Widget, css_class: &str) -> Option<gtk::Widget> {
    let mut pending = vec![root.clone()];
    while let Some(widget) = pending.pop() {
        if widget.has_css_class(css_class) {
            return Some(widget);
        }
        let mut children = Vec::new();
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            children.push(current);
        }
        pending.extend(children.into_iter().rev());
    }
    None
}

/// Where a footer band is being built. Only the rule's horizontal inset and the name the
/// geometry record gives it differ; every vertical measurement is shared, which is the
/// whole point of the band.
#[derive(Clone, Copy)]
pub(crate) enum SettingsFooterSite {
    /// The navigation rail, whose rule is inset to match the nav rows' rounded ends.
    Rail,
    /// A content page, whose column inset already comes from the page padding.
    Page,
}

impl SettingsFooterSite {
    fn rule_inset(self) -> i32 {
        match self {
            Self::Rail => SETTINGS_RAIL_RULE_INSET,
            Self::Page => 0,
        }
    }

    fn rule_class(self) -> &'static str {
        match self {
            Self::Rail => "okp-settings-rail-rule",
            Self::Page => "okp-settings-page-rule",
        }
    }
}

/// Push a footer band to the bottom of a Settings column.
///
/// Both columns of this window end the same way: a hairline rule, then one control row.
/// Building them from one measurement is what puts the rule over the rail's About entry
/// and the rule over a page footer on a single baseline - and it is what a page added
/// later inherits, instead of re-deriving a margin that lands a few pixels off.
///
/// The band is bottom-anchored by an expanding spacer, so the baseline holds whether the
/// column is exactly as tall as its content or the window has been stretched past it.
pub(crate) fn append_settings_footer_band(
    column: &gtk::Box,
    row: &impl IsA<gtk::Widget>,
    site: SettingsFooterSite,
) {
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    column.append(&spacer);

    let band = gtk::Box::new(gtk::Orientation::Vertical, 0);
    band.add_css_class("okp-settings-footer-band");
    band.set_margin_top(SETTINGS_FOOTER_CONTENT_GAP);
    band.set_margin_bottom(SETTINGS_FOOTER_BOTTOM_INSET);

    let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
    rule.add_css_class("okp-settings-footer-rule");
    rule.add_css_class(site.rule_class());
    rule.set_margin_start(site.rule_inset());
    rule.set_margin_end(site.rule_inset());
    rule.set_margin_bottom(SETTINGS_FOOTER_RULE_GAP);
    band.append(&rule);

    // The row is a fixed slot rather than whatever its tallest child happens to measure,
    // and every child is centred in it. That is what makes the footer controls share one
    // centre line by construction instead of by coincidence.
    let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    slot.add_css_class("okp-settings-footer-slot");
    slot.set_height_request(SETTINGS_FOOTER_ROW_SLOT);
    let row = row.as_ref();
    row.set_valign(gtk::Align::Center);
    row.set_hexpand(true);
    slot.append(row);
    band.append(&slot);

    column.append(&band);
}

pub(crate) fn settings_section(title: &str) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
    section.add_css_class("okp-info-section");

    let title = gtk::Label::new(Some(title));
    title.add_css_class("okp-info-section-title");
    title.set_xalign(0.0);
    section.append(&title);
    section
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{descendants_with_class, on_gtk_thread, settle_main_loop, test_application};

    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const PORTAL_TEST_DIR: &str = "OKP_TEST_PORTAL_DIR";

    /// A portal that says dark, on the bus of the player.
    struct DarkPortal;

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl DarkPortal {
        fn read_one(&self, _namespace: String, _key: String) -> zbus::zvariant::Value<'static> {
            zbus::zvariant::Value::U32(1)
        }
    }

    /// The portal is there from here on.
    fn dark_portal() -> zbus::blocking::Connection {
        zbus::blocking::connection::Builder::session()
            .unwrap()
            .serve_at(PORTAL_PATH, DarkPortal)
            .unwrap()
            .name(PORTAL)
            .unwrap()
            .build()
            .unwrap()
    }

    /// How often `what` happened to the portal's program.
    fn times(dir: &Path, what: &str) -> usize {
        fs::read_to_string(dir.join(what)).map_or(0, |lines| lines.lines().count())
    }

    /// Run `test` again in a process of its own, on a bus whose portal has to be started and does
    /// not come up: its program gives up when the file `over` is there, or after 15 seconds, before
    /// the bus does. What the player remembers of the portal is of that process too.
    fn with_a_portal_that_does_not_come_up(test: &str) {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("portal");
        okp_test_fixtures::write_executable(
            &program,
            format!(
                "#!/bin/sh\ncd '{}'\necho >>asked\nn=0\nwhile [ ! -e over ] && [ $n -lt 150 ]; do sleep 0.1; n=$((n+1)); done\necho >>gave-up\nexit 1\n",
                dir.path().display()
            ),
        );
        let bus = crate::file_reveal::test_bus::PrivateBus::with_activatable(&[(
            PORTAL,
            program.to_str().unwrap(),
        )]);
        let output = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", "--ignored", "--nocapture"])
            .arg(format!("settings_window::tests::{test}"))
            .env(PORTAL_TEST_DIR, dir.path())
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .env_remove("GTK_THEME")
            .env_remove("OKP_SETTINGS_COLOR_SCHEME")
            .env_remove("OKP_IDLE_THEME")
            .env_remove("OKP_GTK_THEME_PREVIEW")
            .output()
            .unwrap();
        // The player that the test leaves does not wait for an answer either.
        let at_the_end = times(dir.path(), "gave-up");
        fs::write(dir.path().join("over"), "").unwrap();
        // Its program is gone before its directory is.
        let deadline = Instant::now() + Duration::from_secs(5);
        while times(dir.path(), "gave-up") < times(dir.path(), "asked") && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if let Ok(before) = fs::read_to_string(dir.path().join("leaves")) {
            assert_eq!(before.parse(), Ok(at_the_end), "the exit waited");
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            settle_main_loop(1);
        }
    }

    /// Settings, opened after the main window has asked for its colours.
    fn settings_beside_a_silent_portal(
        dir: &Path,
    ) -> (
        gtk::Window,
        gtk::ApplicationWindow,
        Rc<RefCell<PlayerState>>,
    ) {
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(dir.join("settings.json")),
            ..PlayerState::default()
        }));
        // Newer versions of GTK have waited for the portal themselves by now.
        let before = times(dir, "gave-up");
        // As the main window does, before it exists.
        let first = resolve_live_appearance(&state.borrow().settings);
        open_settings_window(&parent, Rc::clone(&state), Rc::new(StatusToast::new()));
        let window = existing_companion_window(&state, CompanionWindowKind::Settings).unwrap();
        assert_eq!(times(dir, "gave-up"), before, "the window waited");
        assert!(!first.is_dark() && !window.has_css_class("is-dark"));
        until("the portal is asked", || times(dir, "asked") > before);
        (window, parent, state)
    }

    /// #1642
    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_window_opens_before_the_portal_has_answered_and_takes_its_answer_later() {
        let Some(dir) = env::var_os(PORTAL_TEST_DIR).map(PathBuf::from) else {
            with_a_portal_that_does_not_come_up(
                "a_window_opens_before_the_portal_has_answered_and_takes_its_answer_later",
            );
            return;
        };
        on_gtk_thread(move || {
            let (window, parent, state) = settings_beside_a_silent_portal(&dir);
            // It comes up after all.
            let _portal = dark_portal();
            until("the window is dark", || window.has_css_class("is-dark"));
            // The main window takes its colours first and listens once it is built. The answer may
            // come between the two.
            let late = gtk::Window::new();
            watch_system_settings_theme(&late, state);
            until("the late window is dark", || late.has_css_class("is-dark"));
            late.destroy();
            window.destroy();
            parent.destroy();
        });
    }

    /// #1642
    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_portal_that_failed_is_asked_once_and_a_later_change_of_the_desktop_still_arrives() {
        let Some(dir) = env::var_os(PORTAL_TEST_DIR).map(PathBuf::from) else {
            with_a_portal_that_does_not_come_up(
                "a_portal_that_failed_is_asked_once_and_a_later_change_of_the_desktop_still_arrives",
            );
            return;
        };
        on_gtk_thread(move || {
            let (window, parent, state) = settings_beside_a_silent_portal(&dir);
            fs::write(dir.join("over"), "").unwrap();
            until("it gives up", || {
                times(&dir, "gave-up") == times(&dir, "asked")
                    && PORTAL_DARK_SCHEME.load(std::sync::atomic::Ordering::Acquire) == -1
            });
            let asked = times(&dir, "asked");
            for _ in 0..20 {
                assert!(!resolve_live_appearance(&state.borrow().settings).is_dark());
                settle_main_loop(1);
            }
            assert_eq!(times(&dir, "asked"), asked, "asked again");

            // The portal is there now, and the viewer changes the desktop to dark.
            let portal = dark_portal();
            until("the window is dark", || {
                let dark = zbus::zvariant::Value::U32(1);
                let change = ("org.freedesktop.appearance", "color-scheme", dark);
                portal
                    .emit_signal(
                        None::<&str>,
                        PORTAL_PATH,
                        "org.freedesktop.portal.Settings",
                        "SettingChanged",
                        &change,
                    )
                    .unwrap();
                window.has_css_class("is-dark")
            });
            window.destroy();
            parent.destroy();
        });
    }

    /// #1642
    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_portal_that_never_answers_holds_up_neither_the_next_look_nor_the_exit() {
        let Some(dir) = env::var_os(PORTAL_TEST_DIR).map(PathBuf::from) else {
            with_a_portal_that_does_not_come_up(
                "a_portal_that_never_answers_holds_up_neither_the_next_look_nor_the_exit",
            );
            return;
        };
        on_gtk_thread(move || {
            let (window, parent, state) = settings_beside_a_silent_portal(&dir);
            let before = times(&dir, "gave-up");
            let began = Instant::now();
            // Buttons and pictures of the Appearance page look on every click and every frame.
            for _ in 0..1000 {
                assert!(!resolve_live_appearance(&state.borrow().settings).is_dark());
            }
            // With a wait for each this were over eight minutes.
            assert!(began.elapsed() < Duration::from_secs(10));
            window.destroy();
            parent.destroy();
            fs::write(dir.join("leaves"), before.to_string()).unwrap();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn settings_builds_a_page_when_it_is_visited_and_updates_live_on_one_of_them() {
        on_gtk_thread(|| {
            let parent = gtk::ApplicationWindow::builder()
                .application(&test_application())
                .build();
            let root = tempfile::tempdir().unwrap();
            let mut settings = settings::SettingsStore::open_at(root.path().join("settings.json"));
            settings.set_auto_check_updates(false);
            let state = Rc::new(RefCell::new(PlayerState {
                settings,
                ..PlayerState::default()
            }));
            let visit = |page| {
                open_settings_window_at_page(
                    &parent,
                    Rc::clone(&state),
                    Rc::new(StatusToast::new()),
                    Some(page),
                );
                settle_main_loop(5);
                let window =
                    existing_companion_window(&state, CompanionWindowKind::Settings).unwrap();
                descendants_with_class(window.upcast_ref(), "okp-settings-stack")[0]
                    .clone()
                    .downcast::<gtk::Stack>()
                    .unwrap()
            };
            let built = |stack: &gtk::Stack| stack.pages().n_items();

            let stack = visit(SettingsPage::About);
            let window = existing_companion_window(&state, CompanionWindowKind::Settings).unwrap();
            let controllers = window.observe_controllers();
            let space_is_taken = (0..controllers.n_items())
                .filter_map(|index| controllers.item(index).and_downcast())
                .filter(|keys: &gtk::EventControllerKey| {
                    keys.propagation_phase() == gtk::PropagationPhase::Capture
                })
                .any(|keys| {
                    let space = glib::translate::IntoGlib::into_glib(gdk::Key::space);
                    let none = gdk::ModifierType::empty();
                    keys.emit_by_name::<bool>("key-pressed", &[&space, &65_u32, &none])
                });
            assert!(
                space_is_taken,
                "Space pauses instead of pressing a button here"
            );
            assert_eq!(
                built(&stack),
                1,
                "only the page on screen delays the window"
            );
            visit(SettingsPage::Advanced);
            visit(SettingsPage::Updates);
            assert_eq!(
                stack.visible_child_name().as_deref(),
                Some(SettingsPage::Updates.id())
            );
            visit(SettingsPage::About);
            assert_eq!(built(&stack), 3, "a page visited again is not built again");

            let offers = |page: SettingsPage| {
                let page = stack.child_by_name(page.id()).unwrap();
                descendants_with_class(&page, "okp-update-action-surface").len()
            };
            assert_eq!(offers(SettingsPage::Updates), 1);
            assert_eq!(offers(SettingsPage::Advanced), 0);
            close_companion_windows(&state);
            parent.destroy();
        });
    }
}

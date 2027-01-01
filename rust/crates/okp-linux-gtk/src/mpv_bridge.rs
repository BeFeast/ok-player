use super::*;

use crate::video_redraw::{
    VideoRedrawEdges, VideoRedrawSignal, VideoRedrawTarget, video_redraw_trampoline,
};
#[cfg(target_os = "linux")]
use gtk::glib::translate::ToGlibPtr;
use okp_core::network_wait::{NetworkWaitFacts, buffering_label};
use okp_core::playback_failure::PlaybackFailureDiagnostic;
use okp_core::recents_shelf::HistoryItem;
use okp_mpv::PlaybackDiagnostics;
use okp_session::history::disk::DiskQuestions;
#[cfg(target_os = "linux")]
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

struct LinuxRendererEnvironment {
    flatpak: bool,
    dri_accessible: bool,
}

static LINUX_RENDERER_ENVIRONMENT: OnceLock<LinuxRendererEnvironment> = OnceLock::new();

pub(crate) fn configure_linux_renderer_environment() -> LinuxRendererMode {
    let flatpak = flatpak_install_detected(
        env::var_os("FLATPAK_ID").as_deref(),
        Path::new("/.flatpak-info").is_file(),
    );
    let dri_root = env::var_os("OKP_TEST_DRI_DEVICE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/dev/dri"));
    let dri_accessible = accessible_dri_device_exists(&dri_root);
    let mode = okp_core::linux_renderer::select_linux_renderer(flatpak, dri_accessible, false);
    let _ = LINUX_RENDERER_ENVIRONMENT.set(LinuxRendererEnvironment {
        flatpak,
        dri_accessible,
    });
    // The native Wayland plane asks whether VA-API works before it picks mpv's
    // DMA-BUF output (#1227); answer that while GTK starts.
    if dri_accessible && env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty()) {
        crate::vaapi_probe::prefetch();
    }
    if let Some(units) = env::var_os("OKP_APPIMAGE_HOST_FALLBACKS") {
        eprintln!(
            "AppImage host fallback libraries in use: {}",
            units.to_string_lossy()
        );
    }

    for (name, value) in mode.environment_overrides() {
        // SAFETY: this is the first statement in `main`, before GTK,
        // Velopack, or any application worker thread is initialized.
        unsafe {
            env::set_var(name, value);
        }
    }

    let wayland_available =
        env_var_non_empty("WAYLAND_DISPLAY") || env_var_non_empty("WAYLAND_SOCKET");
    let x11_available = env_var_non_empty("DISPLAY");
    let gdk_backend = env::var("GDK_BACKEND").ok();
    let gsk_renderer = env::var("GSK_RENDERER").ok();
    let existing_gdk_disable = env::var("GDK_DISABLE").ok();
    let gdk_disable_override = okp_core::linux_renderer::x11_gdk_disable_override(
        gdk_backend.as_deref(),
        wayland_available,
        x11_available,
        gsk_renderer.as_deref(),
        existing_gdk_disable.as_deref(),
    );
    if let Some(ref value) = gdk_disable_override {
        // SAFETY: still before GTK, Velopack, or any worker thread starts.
        unsafe {
            env::set_var("GDK_DISABLE", value);
        }
    }

    eprintln!(
        "Renderer policy: mode={} flatpak={} dri-accessible={} backend={} hwdec={} render-api={} gsk-renderer={}{}",
        mode.label(),
        flatpak,
        dri_accessible,
        if mode.requires_software_surface() {
            "libmpv-software"
        } else {
            "automatic"
        },
        mode.mpv_hwdec_override().unwrap_or("settings"),
        if mode.requires_software_surface() {
            "sw"
        } else {
            "default"
        },
        if mode.requires_software_surface() {
            "cairo"
        } else {
            "default"
        },
        gdk_disable_override
            .as_deref()
            .map(|value| format!(" gdk-disable={value}"))
            .unwrap_or_default()
    );
    mode
}

fn env_var_non_empty(name: &str) -> bool {
    env::var_os(name).is_some_and(|value| !value.is_empty())
}

pub(crate) fn linux_renderer_mode(automatic_wayland: bool) -> LinuxRendererMode {
    LINUX_RENDERER_ENVIRONMENT
        .get()
        .map_or(LinuxRendererMode::Automatic, |environment| {
            okp_core::linux_renderer::select_linux_renderer(
                environment.flatpak,
                environment.dri_accessible,
                automatic_wayland,
            )
        })
}

pub(crate) fn flatpak_install_detected(
    flatpak_id: Option<&std::ffi::OsStr>,
    sandbox_marker_exists: bool,
) -> bool {
    flatpak_id.is_some_and(|value| !value.is_empty()) || sandbox_marker_exists
}

pub(crate) fn accessible_dri_device_exists(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        (name.starts_with("renderD") || name.starts_with("card"))
            && fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(entry.path())
                .is_ok()
    })
}

pub(crate) fn accessible_dri_render_device_exists(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("renderD")
            && fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(entry.path())
                .is_ok()
    })
}

fn software_gl_env_forced() -> bool {
    env::var("LIBGL_ALWAYS_SOFTWARE").ok().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    })
}

pub(crate) fn wayland_vaapi_interop_allowed() -> bool {
    let dri_root = env::var_os("OKP_TEST_DRI_DEVICE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/dev/dri"));
    okp_core::linux_renderer::allow_wayland_vaapi_interop(
        accessible_dri_render_device_exists(&dri_root),
        software_gl_env_forced(),
    )
}

pub(crate) struct NativeRenderNotifier {
    alive: AtomicBool,
    pending: Mutex<NativeRenderRequest>,
    wake: std::sync::Condvar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NativeRenderRequest {
    pending: bool,
    force: bool,
}

impl NativeRenderNotifier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            alive: AtomicBool::new(true),
            pending: Mutex::new(NativeRenderRequest::default()),
            wake: std::sync::Condvar::new(),
        })
    }

    fn notify(&self) {
        self.queue(false);
    }

    fn force_render(&self) {
        self.queue(true);
    }

    fn queue(&self, force: bool) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        let mut request = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        request.pending = true;
        request.force |= force;
        self.wake.notify_one();
    }

    fn wait(&self) -> Option<NativeRenderRequest> {
        let mut request = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !request.pending && self.alive.load(Ordering::Acquire) {
            request = self
                .wake
                .wait(request)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        let next = *request;
        *request = NativeRenderRequest::default();
        Some(next)
    }

    fn disable(&self) {
        self.alive.store(false, Ordering::Release);
        self.wake.notify_all();
    }
}

pub(crate) struct NativeRenderLoop {
    notifier: Arc<NativeRenderNotifier>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl NativeRenderLoop {
    fn start(
        plane: Arc<NativeVideoPlane>,
        update_handle: okp_mpv::RenderUpdateHandle,
    ) -> Result<Self, String> {
        let notifier = NativeRenderNotifier::new();
        let thread_notifier = Arc::clone(&notifier);
        let join = std::thread::Builder::new()
            .name("okp-native-render".to_owned())
            .spawn(move || {
                if !plane.make_current() {
                    eprintln!("Failed to activate the native Wayland/EGL render thread");
                    return;
                }
                while let Some(request) = thread_notifier.wait() {
                    let has_frame = update_handle.update_has_frame();
                    if !request.force && !has_frame {
                        continue;
                    }
                    let Some(size) = plane.prepare_frame() else {
                        break;
                    };
                    if let Err(error) = update_handle.render_current_frame(size.width, size.height)
                    {
                        eprintln!("mpv native render failed: {error}");
                        break;
                    }
                    if !plane.swap() {
                        eprintln!("Native Wayland/EGL video swap failed");
                        break;
                    }
                    update_handle.report_swap();
                }
                let _ = plane.release_current();
            })
            .map_err(|error| format!("spawning the native render thread failed: {error}"))?;
        Ok(Self {
            notifier,
            join: Some(join),
        })
    }

    fn callback_context(&self) -> *mut libc::c_void {
        Arc::as_ptr(&self.notifier) as *mut libc::c_void
    }

    pub(crate) fn request_render(&self) {
        self.notifier.force_render();
    }

    pub(crate) fn render_for_screenshot(&self) {
        // The video paths are callback-driven. A paused video may otherwise have
        // no render after mpv accepts screenshot-to-file, starving the capture
        // of the current libmpv frame.
        self.request_render();
    }

    /// Stops the notifier and waits briefly for the render thread.
    ///
    /// Returns `true` when the thread has fully joined and it is safe to free
    /// the EGL plane / mpv render context. On timeout, ownership of the worker
    /// stays in this value so a shutdown caller can keep the render resources
    /// alive or cross the process boundary without detaching a live renderer.
    pub(crate) fn stop_and_join(&mut self) -> bool {
        self.notifier.disable();
        let Some(join) = self.join.take() else {
            return true;
        };
        // Never block window destroy/unrealize on a stuck render thread — that left the
        // candidate headless close waiter staring at an IsViewable shell forever.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while !join.is_finished() {
            if std::time::Instant::now() >= deadline {
                eprintln!(
                    "Native Wayland/EGL render thread exceeded the close join deadline; \
                     retaining render resources until process exit"
                );
                self.join = Some(join);
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if join.join().is_err() {
            eprintln!("Native Wayland/EGL render thread panicked");
        }
        true
    }
}

impl Drop for NativeRenderLoop {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

unsafe extern "C" fn native_render_update_trampoline(ctx: *mut libc::c_void) {
    let Some(notifier) = (unsafe { (ctx as *const NativeRenderNotifier).as_ref() }) else {
        return;
    };
    notifier.notify();
}

pub(crate) fn is_wayland_display(display_type_name: &str) -> bool {
    display_type_name == "GdkWaylandDisplay"
}

#[cfg(target_os = "linux")]
fn wayland_display_resource(display: &gdk::Display) -> Option<NativeWaylandDisplay> {
    type GetWaylandDisplay =
        unsafe extern "C" fn(display: *mut gtk::gdk::ffi::GdkDisplay) -> *mut libc::c_void;

    if !is_wayland_display(display.type_().name()) {
        return None;
    }

    // Resolve the backend accessor at runtime: GTK builds without Wayland
    // support keep compiling and use the existing no-native-display path.
    let symbol = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"gdk_wayland_display_get_wl_display".as_ptr(),
        )
    };
    if symbol.is_null() {
        return None;
    }

    let get_wayland_display =
        unsafe { std::mem::transmute::<*mut libc::c_void, GetWaylandDisplay>(symbol) };
    let pointer = NonNull::new(unsafe { get_wayland_display(display.to_glib_none().0) })?;
    // GDK owns the wl_display. Its cloned GObject reference is retained by
    // okp-mpv until the render context has been freed.
    Some(unsafe { NativeWaylandDisplay::new(pointer, display.clone()) })
}

#[cfg(not(target_os = "linux"))]
fn wayland_display_resource(_display: &gdk::Display) -> Option<NativeWaylandDisplay> {
    None
}

fn start_event_pump_for_session(mpv: &mut Mpv) {
    let headless_fit_session = std::env::var_os("OKP_MAIN_WINDOW_FIT_ONLY")
        .is_some_and(|value| value == std::ffi::OsStr::new("1"));
    // Headless or non-PipeWire sessions: libmpv's PipeWire device enumeration
    // can stall the engine core inside `pw_thread_loop_stop` when no PipeWire
    // daemon is reachable, and the UI thread's next property write waits with
    // it (#1276, #1285).
    let audio_devices_disabled = std::env::var_os("OKP_DISABLE_AUDIO_DEVICES")
        .is_some_and(|value| value == std::ffi::OsStr::new("1"));
    if headless_fit_session {
        eprintln!("headless fit smoke: audio-device observation disabled");
        mpv.start_event_pump_without_audio_devices();
    } else if audio_devices_disabled {
        eprintln!("audio-device observation disabled (OKP_DISABLE_AUDIO_DEVICES)");
        mpv.start_event_pump_without_audio_devices();
    } else if !okp_mpv::audio_device_observation_available() {
        eprintln!("audio-device observation disabled (no reachable PipeWire daemon)");
        mpv.start_event_pump_without_audio_devices();
    } else {
        mpv.start_event_pump();
    }
}

pub(crate) fn connect_mpv(
    video_host: &VideoHost,
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
) {
    let fullscreen_area = match video_host {
        VideoHost::Native { area, .. } => Some(area.clone()),
        VideoHost::Gtk(_) | VideoHost::Software(_) => None,
    };
    let fullscreen_state = Rc::clone(&state);
    window.connect_notify_local(Some("fullscreened"), move |window, _| {
        let is_fullscreen = window.is_fullscreen();
        // A single notify answers a single request. While a newer one is still in
        // flight the hold stays up: this allocation describes an intermediate
        // step, not the geometry the compositor will settle on.
        let released = {
            let mut state = fullscreen_state.borrow_mut();
            state.fullscreen_toggle.observe(is_fullscreen);
            (!state.fullscreen_toggle.transition_pending())
                .then(|| state.fullscreen_toggle.release_held_geometry())
        };
        match (released, fullscreen_area.as_ref()) {
            // Replay the last allocation the hold deferred, so a resize that
            // landed mid-transition is applied rather than dropped.
            (Some(Some(geometry)), _) => {
                apply_native_video_geometry(&fullscreen_state, geometry, true);
            }
            (Some(None), Some(area)) => sync_native_video_geometry(area, &fullscreen_state, true),
            _ => {}
        }
        log_fullscreen_video_geometry(
            window,
            &fullscreen_state,
            if is_fullscreen {
                "fullscreen-ack-enter"
            } else {
                "fullscreen-ack-leave"
            },
        );
    });

    match video_host {
        VideoHost::Native {
            area,
            container,
            auto_fallback,
        } => connect_native_mpv(area, container, *auto_fallback, state, launch_delivery),
        VideoHost::Gtk(area) => connect_gtk_mpv(area, state, launch_delivery),
        VideoHost::Software(area) => connect_software_mpv(area, state, launch_delivery),
    }
}

pub(crate) fn mark_startup_window_mapped(
    launch_delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
) {
    if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
        eprintln!("startup launch lifecycle: window mapped");
    }
    crate::load_steps::log_load_step("window-mapped");
    let released = launch_delivery.borrow_mut().mark_window_mapped();
    apply_ready_startup_launch(launch_delivery, state, released);
}

pub(crate) fn mark_startup_player_ready(
    launch_delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
) {
    if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
        eprintln!("startup launch lifecycle: player ready");
    }
    crate::load_steps::log_load_step("engine-created");
    let released = launch_delivery.borrow_mut().mark_player_ready();
    apply_ready_startup_launch(launch_delivery, state, released);
}

fn apply_ready_startup_launch(
    launch_delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    released: Option<ReleasedLaunchRequest>,
) {
    if released.is_none() {
        return;
    }
    if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
        eprintln!("startup launch lifecycle: delivering after map and player readiness");
    }
    apply_released_launch_requests(launch_delivery, state, released);
}

fn connect_native_mpv(
    video_area: &gtk::DrawingArea,
    container: &gtk::Stack,
    auto_fallback: bool,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
) {
    // The Wayland embed contract fixes the surface size into the engine when it
    // is created, and mpv keeps configuring against that size until a later
    // allocation reaches it. Building the engine on `realize` alone therefore
    // hands it a 1x1 placeholder whenever the host widget has not been
    // allocated yet - and on a launch that carries media, the first frames are
    // decoded and presented against that placeholder. Realize and the first
    // allocation arrive in either order, so whichever one completes the pair
    // starts the engine, exactly once.
    let started = Rc::new(NativeStartLatch::default());
    let fallback_started = Rc::new(Cell::new(false));

    let realize_state = Rc::clone(&state);
    let realize_container = container.clone();
    let realize_started = Rc::clone(&started);
    let realize_fallback_started = Rc::clone(&fallback_started);
    let realize_launch = Rc::clone(&launch_delivery);
    video_area.connect_realize(move |area| {
        start_native_mpv(
            area,
            &realize_container,
            auto_fallback,
            &realize_state,
            &realize_launch,
            &realize_started,
            &realize_fallback_started,
        );
    });

    let start_state = Rc::clone(&state);
    let start_container = container.clone();
    let start_started = Rc::clone(&started);
    let start_fallback_started = Rc::clone(&fallback_started);
    let start_launch = Rc::clone(&launch_delivery);
    let resize_state = Rc::clone(&state);
    video_area.connect_resize(move |area, width, height| {
        debug_assert_eq!((width, height), (area.width(), area.height()));
        start_native_mpv(
            area,
            &start_container,
            auto_fallback,
            &start_state,
            &start_launch,
            &start_started,
            &start_fallback_started,
        );
        match offer_native_video_geometry(area, &resize_state) {
            fullscreen_toggle::GeometryDisposition::Held => {
                log_fullscreen_video_geometry_from_area(
                    area,
                    &resize_state,
                    "resize-held-for-fullscreen-ack",
                );
            }
            fullscreen_toggle::GeometryDisposition::Apply(geometry) => {
                apply_native_video_geometry(&resize_state, geometry, true);
            }
        }
    });

    let unrealize_started = Rc::clone(&started);
    let unrealize_state = Rc::clone(&state);
    let unrealize_launch = Rc::clone(&launch_delivery);
    video_area.connect_unrealize(move |_| {
        // A later realization must be able to build the engine again.
        unrealize_started.reset();
        let mut state = unrealize_state.borrow_mut();
        // A live native session is torn down below and rebuilt only by the next realization,
        // which reports the player ready again: launches wait for it rather than reach an
        // engine without a video plane. (A failed native start never stored a plane; the GTK
        // fallback owns readiness then.)
        if state.native_video_plane.is_some() {
            unrealize_launch.borrow_mut().mark_player_unavailable();
        }
        let uses_wayland_dmabuf = state
            .mpv
            .as_ref()
            .is_some_and(okp_mpv::Mpv::uses_wayland_dmabuf);
        if let Some(mpv) = state.mpv.as_mut() {
            let _ = unsafe { mpv.set_render_update_callback(None, std::ptr::null_mut()) };
        }
        let render_joined = if let Some(mut render_loop) = state.native_render_loop.take() {
            render_loop.stop_and_join()
        } else {
            true
        };
        if !render_joined {
            // Render thread may still call into the mpv render context / EGL
            // plane. Skip teardown and leak until process exit (close → quit).
            if let Some(mpv) = state.mpv.take() {
                std::mem::forget(mpv);
            }
            state.native_video_plane = None;
            return;
        }
        if let Some(plane) = state.native_video_plane.as_ref() {
            let _ = plane.make_current();
        }
        if let Some(mpv) = state.mpv.as_mut() {
            mpv.destroy_render_context();
        }
        if uses_wayland_dmabuf {
            state.mpv.take();
        }
        if let Some(plane) = state.native_video_plane.as_ref() {
            plane.disable();
        }
        state.native_video_plane = None;
    });
}

/// Whether the video host can carry an engine yet.
///
/// Both edges are required. A realized widget is the one that owns the
/// `wl_surface` the plane is built on; a positive allocation is the only size
/// that is not a placeholder, and the Wayland embed contract fixes that size
/// into the engine at creation. GTK delivers realization and the first
/// allocation in either order, so neither one alone is a readiness signal.
pub(crate) const fn native_engine_host_is_ready(realized: bool, width: i32, height: i32) -> bool {
    realized && width > 0 && height > 0
}

/// The one-shot gate between the host widget's realize/resize edges and the engine start.
/// Whichever edge completes [`native_engine_host_is_ready`] claims it, exactly once per
/// realization; `unrealize` resets it so the next realization starts a new engine.
#[derive(Default)]
pub(crate) struct NativeStartLatch {
    started: Cell<bool>,
}

impl NativeStartLatch {
    /// True for the single call that should start the engine now.
    pub(crate) fn claim(&self, realized: bool, width: i32, height: i32) -> bool {
        if self.started.get() || !native_engine_host_is_ready(realized, width, height) {
            return false;
        }
        self.started.set(true);
        true
    }

    pub(crate) fn reset(&self) {
        self.started.set(false);
    }
}

/// Build the native Wayland/EGL video plane and its engine once the host widget
/// is both realized (so it has a `wl_surface`) and allocated (so the size handed
/// to the engine is the real one). Runs at most once per realization.
fn start_native_mpv(
    area: &gtk::DrawingArea,
    container: &gtk::Stack,
    auto_fallback: bool,
    state: &Rc<RefCell<PlayerState>>,
    launch_delivery: &LaunchDeliveryGate,
    started: &Rc<NativeStartLatch>,
    fallback_started: &Rc<Cell<bool>>,
) {
    if !started.claim(area.is_realized(), area.width(), area.height()) {
        return;
    }
    if !wayland_vaapi_interop_allowed() {
        schedule_gtk_mpv_fallback(
            container,
            fallback_started,
            state,
            launch_delivery,
            auto_fallback,
            "No accessible DRI render device for native Wayland/EGL VA-API interop".to_owned(),
        );
        return;
    }
    let plane = match NativeVideoPlane::create(area) {
        Ok(plane) => plane,
        Err(error) => {
            schedule_gtk_mpv_fallback(
                container,
                fallback_started,
                state,
                launch_delivery,
                auto_fallback,
                format!("Failed to create the native Wayland/EGL video plane: {error}"),
            );
            return;
        }
    };
    if !plane.make_current() {
        schedule_gtk_mpv_fallback(
            container,
            fallback_started,
            state,
            launch_delivery,
            auto_fallback,
            "Failed to activate the native Wayland/EGL video context".to_owned(),
        );
        return;
    }
    // mpv's DMA-BUF output only presents VA-API (or DRM PRIME) surfaces; without
    // a VA driver that initializes it cannot build the video chain at all, even
    // with hardware decoding off, and playback ends with error -16 (#1227). The
    // OpenGL render API on the same native plane needs no VA-API.
    let vaapi = crate::vaapi_probe::probe();
    let current_desktop = env::var("XDG_CURRENT_DESKTOP").ok();
    let session_desktop = env::var("XDG_SESSION_DESKTOP").ok();
    let hyprland_signature =
        env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|value| !value.is_empty());
    let kde_full_session = env::var_os("KDE_FULL_SESSION").is_some_and(|value| !value.is_empty());
    let dmabuf_override = env::var("OKP_WAYLAND_DMABUF").ok();
    let use_dmabuf = okp_core::linux_renderer::use_wayland_dmabuf_output_for_compositor(
        vaapi.is_usable(),
        current_desktop.as_deref(),
        session_desktop.as_deref(),
        hyprland_signature,
        kde_full_session,
        dmabuf_override.as_deref(),
    );
    match vaapi {
        crate::vaapi_probe::VaapiProbe::Usable {
            node, major, minor, ..
        } if use_dmabuf => eprintln!(
            "Wayland DMA-BUF video output: VA-API {major}.{minor} on {}",
            node.display()
        ),
        crate::vaapi_probe::VaapiProbe::Usable {
            node, major, minor, ..
        } => eprintln!(
            "Wayland DMA-BUF video output disabled for this compositor (VA-API {major}.{minor} on {}); using the native Wayland/EGL OpenGL render API",
            node.display()
        ),
        crate::vaapi_probe::VaapiProbe::Unavailable(reason) => eprintln!(
            "Wayland DMA-BUF video output needs VA-API ({reason}); using the OpenGL render API"
        ),
    }
    let dmabuf_target = use_dmabuf
        .then(|| wayland_dmabuf_target(area, &plane).ok())
        .flatten();
    let render_size = native_render_size(area.width(), area.height(), native_surface_scale(area));
    let Some(mut mpv) =
        create_configured_native_mpv(state, dmabuf_target, render_size, wayland_scale_units(area))
    else {
        return;
    };
    let display = area.display();
    let native_wayland_display = wayland_display_resource(&display);
    if native_wayland_display.is_none() {
        schedule_gtk_mpv_fallback(
            container,
            fallback_started,
            state,
            launch_delivery,
            auto_fallback,
            "GDK Wayland native display is unavailable for direct VAAPI interop".to_owned(),
        );
        return;
    }
    if let Err(error) = mpv.create_render_context(native_wayland_display, true) {
        schedule_gtk_mpv_fallback(
            container,
            fallback_started,
            state,
            launch_delivery,
            auto_fallback,
            format!("Failed to create mpv native render context: {error}"),
        );
        return;
    }
    let update_handle = match mpv.render_update_handle() {
        Ok(handle) => handle,
        Err(error) => {
            mpv.destroy_render_context();
            schedule_gtk_mpv_fallback(
                container,
                fallback_started,
                state,
                launch_delivery,
                auto_fallback,
                format!("Failed to capture the mpv native render handle: {error}"),
            );
            return;
        }
    };
    if !plane.release_current() {
        mpv.destroy_render_context();
        schedule_gtk_mpv_fallback(
            container,
            fallback_started,
            state,
            launch_delivery,
            auto_fallback,
            "Failed to transfer the native Wayland/EGL context to the render thread".to_owned(),
        );
        return;
    }
    let render_loop = match NativeRenderLoop::start(Arc::clone(&plane), update_handle) {
        Ok(render_loop) => render_loop,
        Err(error) => {
            let _ = plane.make_current();
            mpv.destroy_render_context();
            schedule_gtk_mpv_fallback(
                container,
                fallback_started,
                state,
                launch_delivery,
                auto_fallback,
                error,
            );
            return;
        }
    };
    if let Err(error) = unsafe {
        mpv.set_render_update_callback(
            Some(native_render_update_trampoline),
            render_loop.callback_context(),
        )
    } {
        eprintln!("Failed to install the mpv native render callback: {error}");
        drop(render_loop);
        let _ = plane.make_current();
        mpv.destroy_render_context();
        schedule_gtk_mpv_fallback(
            container,
            fallback_started,
            state,
            launch_delivery,
            auto_fallback,
            format!("Failed to install the mpv native render callback: {error}"),
        );
        return;
    }

    start_event_pump_for_session(&mut mpv);
    {
        let mut state = state.borrow_mut();
        state.native_video_plane = Some(plane);
        state.native_render_loop = Some(render_loop);
        state.mpv = Some(mpv);
        state.text_direction = None; // the new engine follows the text
    }
    // A plane built into an already-rounded shell has to pick the mask up at
    // creation; it is square only while maximized or fullscreen (#778).
    sync_native_plane_corner_radius_from_widget(area, state);
    if let Some(surface) = area.native().and_then(|native| native.surface())
        && surface.find_property("scale").is_some()
    {
        let scale_state = Rc::clone(state);
        let scale_area = area.clone();
        surface.connect_notify_local(
            Some("scale"),
            move |_, _| match offer_native_video_geometry(&scale_area, &scale_state) {
                fullscreen_toggle::GeometryDisposition::Held => {
                    log_fullscreen_video_geometry_from_area(
                        &scale_area,
                        &scale_state,
                        "scale-held-for-fullscreen-ack",
                    );
                }
                fullscreen_toggle::GeometryDisposition::Apply(geometry) => {
                    apply_native_video_geometry(&scale_state, geometry, true);
                }
            },
        );
    }
    schedule_audio_device_restore(state);
    try_pending_audio_device_restore(state);
    mark_startup_player_ready(launch_delivery, state);
    area.queue_draw();
}

/// Bounded wait for the compositor to acknowledge a fullscreen request.
///
/// A compositor is free to ignore or refuse the request, in which case no
/// `fullscreened` notify ever arrives. Without this ceiling the acknowledgement
/// hold — and with it the native video plane's geometry — would last for the
/// lifetime of the window.
pub(crate) const FULLSCREEN_ACK_TIMEOUT: Duration = Duration::from_millis(350);

/// What the acknowledgement timeout needs from the toplevel and its main loop.
///
/// The player window is the only production implementation. Tests drive the same
/// request and timeout code with a manual clock and no display server.
pub(crate) trait FullscreenAckWindow: Clone + 'static {
    /// Run `expired` once on the main loop after `delay`.
    fn schedule_ack_timeout(&self, delay: Duration, expired: Box<dyn FnOnce()>);
    /// The fullscreen state the platform reports, whatever was asked for.
    fn reports_fullscreen(&self) -> bool;
    /// Ask the platform once more for a state it never confirmed.
    fn reissue_fullscreen_request(&self, is_fullscreen: bool);
    /// Give the native video plane the allocation the hold deferred.
    fn apply_released_geometry(
        &self,
        state: &Rc<RefCell<PlayerState>>,
        geometry: fullscreen_toggle::VideoPlaneGeometry,
    );
    fn log_ack_boundary(&self, state: &Rc<RefCell<PlayerState>>, boundary: &str);
}

impl FullscreenAckWindow for gtk::ApplicationWindow {
    fn schedule_ack_timeout(&self, delay: Duration, expired: Box<dyn FnOnce()>) {
        glib::timeout_add_local_once(delay, expired);
    }

    fn reports_fullscreen(&self) -> bool {
        self.is_fullscreen()
    }

    fn reissue_fullscreen_request(&self, is_fullscreen: bool) {
        // A window manager can lose a state change issued while it is still
        // reconfiguring the same toplevel (the compact-restore resize races
        // the fullscreen request), and GTK never re-sends a request it
        // believes is already recorded. Re-drive the GTK state and, on X11,
        // re-send the EWMH state message itself.
        if is_fullscreen {
            self.fullscreen();
        } else {
            self.unfullscreen();
        }
        let _ = reassert_window_fullscreen_on_x11(self, is_fullscreen);
    }

    fn apply_released_geometry(
        &self,
        state: &Rc<RefCell<PlayerState>>,
        geometry: fullscreen_toggle::VideoPlaneGeometry,
    ) {
        apply_native_video_geometry(state, geometry, true);
    }

    fn log_ack_boundary(&self, state: &Rc<RefCell<PlayerState>>, boundary: &str) {
        log_fullscreen_video_geometry(self, state, boundary);
    }
}

/// Record an explicit fullscreen request and arm its acknowledgement timeout.
pub(crate) fn request_fullscreen(
    window: &impl FullscreenAckWindow,
    state: &Rc<RefCell<PlayerState>>,
    is_fullscreen: bool,
) {
    let generation = state.borrow_mut().fullscreen_toggle.request(is_fullscreen);
    arm_fullscreen_ack_timeout(window, state, generation);
}

/// Flip the fullscreen intent, arm the acknowledgement timeout, and report the
/// window operation the caller must perform.
pub(crate) fn toggle_fullscreen_intent(
    window: &impl FullscreenAckWindow,
    state: &Rc<RefCell<PlayerState>>,
) -> fullscreen_toggle::FullscreenAction {
    let (action, generation) = {
        let mut state = state.borrow_mut();
        let action = state.fullscreen_toggle.toggle();
        (action, state.fullscreen_toggle.generation())
    };
    arm_fullscreen_ack_timeout(window, state, generation);
    action
}

fn arm_fullscreen_ack_timeout<W: FullscreenAckWindow>(
    window: &W,
    state: &Rc<RefCell<PlayerState>>,
    generation: u64,
) {
    let expired_window = window.clone();
    let state = Rc::clone(state);
    let expired = move || {
        let window = expired_window;
        let is_fullscreen = window.reports_fullscreen();
        let outcome = state
            .borrow_mut()
            .fullscreen_toggle
            .settle_timed_out_request(generation, is_fullscreen);
        match outcome {
            fullscreen_toggle::AckTimeout::RetryRequest { is_fullscreen } => {
                window.log_ack_boundary(&state, "fullscreen-ack-retry");
                window.reissue_fullscreen_request(is_fullscreen);
                // The re-issued request gets the same bounded deadline.
                arm_fullscreen_ack_timeout(&window, &state, generation);
            }
            fullscreen_toggle::AckTimeout::ForceReleased { geometry } => {
                window.log_ack_boundary(&state, "fullscreen-ack-timeout");
                if let Some(geometry) = geometry {
                    window.apply_released_geometry(&state, geometry);
                }
            }
            fullscreen_toggle::AckTimeout::AlreadySettled
            | fullscreen_toggle::AckTimeout::Superseded => {}
        }
    };
    window.schedule_ack_timeout(FULLSCREEN_ACK_TIMEOUT, Box::new(expired));
}

fn area_video_plane_geometry(area: &gtk::DrawingArea) -> fullscreen_toggle::VideoPlaneGeometry {
    fullscreen_toggle::VideoPlaneGeometry {
        width: area.width().max(1),
        height: area.height().max(1),
        scale: native_surface_scale(area),
    }
}

/// The radius the rounded shell is currently drawn with, logical px, or 0
/// when the window is square. Maximized and fullscreen windows are square:
/// GTK sets the `maximized`/`fullscreen` style classes that switch off the
/// stylesheet's `border-radius`, so the plane must follow them exactly (#778).
pub(crate) fn shell_corner_radius(window: &impl IsA<gtk::Window>) -> i32 {
    let window = window.as_ref();
    if window.is_maximized() || window.is_fullscreen() || window.has_css_class("is-tiled") {
        0
    } else {
        crate::css::SHELL_CORNER_RADIUS_PX
    }
}

/// Round or square the retained EGL plane to match the shell above it, and
/// present once so the change shows without waiting for a video frame. The
/// plane is a square, opaque subsurface below the GTK toplevel, so wherever
/// the shell is rounded its corners have to be cut away here (#778).
pub(crate) fn sync_native_plane_corner_radius(state: &Rc<RefCell<PlayerState>>, radius: i32) {
    let state = state.borrow();
    let Some(plane) = state.native_video_plane.as_ref() else {
        return;
    };
    plane.set_corner_radius(radius);
    if let Some(render_loop) = state.native_render_loop.as_ref() {
        render_loop.request_render();
    }
}

/// Re-read the shell radius off the widget's own toplevel and apply it.
pub(crate) fn sync_native_plane_corner_radius_from_widget(
    widget: &impl IsA<gtk::Widget>,
    state: &Rc<RefCell<PlayerState>>,
) {
    let Some(window) = widget
        .as_ref()
        .root()
        .and_then(|root| root.downcast::<gtk::Window>().ok())
    else {
        return;
    };
    sync_native_plane_corner_radius(state, shell_corner_radius(&window));
}

/// Hand the widget's current allocation to the fullscreen policy, which either
/// clears it for immediate application or stashes it for replay once an
/// outstanding fullscreen transition settles.
fn offer_native_video_geometry(
    area: &gtk::DrawingArea,
    state: &Rc<RefCell<PlayerState>>,
) -> fullscreen_toggle::GeometryDisposition {
    let geometry = area_video_plane_geometry(area);
    state
        .borrow_mut()
        .fullscreen_toggle
        .offer_geometry(geometry)
}

fn sync_native_video_geometry(
    area: &gtk::DrawingArea,
    state: &Rc<RefCell<PlayerState>>,
    force_render: bool,
) {
    apply_native_video_geometry(state, area_video_plane_geometry(area), force_render);
}

fn apply_native_video_geometry(
    state: &Rc<RefCell<PlayerState>>,
    geometry: fullscreen_toggle::VideoPlaneGeometry,
    force_render: bool,
) {
    let fullscreen_toggle::VideoPlaneGeometry {
        width,
        height,
        scale,
    } = geometry;
    let width = width.max(1);
    let height = height.max(1);
    let render_size = native_render_size(width, height, scale);
    let state = state.borrow();
    let Some(plane) = state.native_video_plane.as_ref() else {
        return;
    };
    plane.resize(width, height, scale);
    if let Some(mpv) = state.mpv.as_ref()
        && let Err(error) =
            mpv.set_wayland_dmabuf_geometry(render_size, wayland_scale_units_for(scale))
    {
        eprintln!("Failed to resize the embedded Wayland video surface: {error}");
    }
    if force_render && let Some(render_loop) = state.native_render_loop.as_ref() {
        render_loop.request_render();
    }
}

pub(crate) fn log_fullscreen_video_geometry(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    boundary: &str,
) {
    if env::var_os("OKP_DEBUG_WINDOW_FIT").is_none() {
        return;
    }
    let state = state.borrow();
    let Some(geometry) = state
        .native_video_plane
        .as_ref()
        .map(|plane| plane.geometry_snapshot())
    else {
        eprintln!(
            "fullscreen geometry: boundary={boundary} fullscreen={} toplevel={}x{} native=unavailable",
            window.is_fullscreen(),
            window.width().max(1),
            window.height().max(1),
        );
        return;
    };
    eprintln!(
        "fullscreen geometry: boundary={boundary} fullscreen={} toplevel={}x{} native_surface_requested={}x{}+0,0 native_subsurface_requested={}x{}+0,0 native_buffer_requested={}x{} native_surface_applied={}x{}+0,0 native_subsurface_applied={}x{}+0,0 native_buffer_applied={}x{}",
        window.is_fullscreen(),
        window.width().max(1),
        window.height().max(1),
        geometry.requested_width,
        geometry.requested_height,
        geometry.requested_width,
        geometry.requested_height,
        geometry.requested_buffer_width,
        geometry.requested_buffer_height,
        geometry.applied_width,
        geometry.applied_height,
        geometry.applied_width,
        geometry.applied_height,
        geometry.applied_buffer_width,
        geometry.applied_buffer_height,
    );
}

fn log_fullscreen_video_geometry_from_area(
    area: &gtk::DrawingArea,
    state: &Rc<RefCell<PlayerState>>,
    boundary: &str,
) {
    let Some(window) = area
        .root()
        .and_then(|root| root.downcast::<gtk::ApplicationWindow>().ok())
    else {
        return;
    };
    log_fullscreen_video_geometry(&window, state, boundary);
}

fn schedule_gtk_mpv_fallback(
    container: &gtk::Stack,
    fallback_started: &Rc<Cell<bool>>,
    state: &Rc<RefCell<PlayerState>>,
    launch_delivery: &LaunchDeliveryGate,
    auto_fallback: bool,
    reason: String,
) {
    if !auto_fallback {
        eprintln!("{reason}. Set OKP_VIDEO_BACKEND=gtk to use the compatibility path.");
        return;
    }
    if fallback_started.replace(true) {
        return;
    }

    eprintln!("{reason}; falling back to GtkGLArea");
    let container = container.clone();
    let state = Rc::clone(state);
    let launch_delivery = Rc::clone(launch_delivery);
    glib::idle_add_local_once(move || {
        state.borrow_mut().presentation_recorder = PresentationRecorder::from_env(
            okp_core::presentation_evidence::PresentationBackend::GtkGlArea,
        );
        let area = gtk_video_area();
        connect_gtk_mpv(&area, Rc::clone(&state), launch_delivery);
        container.add_named(&area, Some("gtk-glarea-fallback"));
        container.set_visible_child(&area);
        // A child added during native fallback may not realize until a later layout pass. Start
        // Gtk/libmpv now; the shared startup gate still prevents payload delivery until the main
        // window's map edge has been observed.
        gtk::prelude::WidgetExt::realize(&area);
    });
}

fn resize_gtk_gl_area(
    state: &RefCell<PlayerState>,
    width: i32,
    height: i32,
    software_gl: bool,
    queue_render: impl FnOnce(),
) {
    state.borrow_mut().render_target_size =
        (width > 0 && height > 0).then_some(okp_mpv::RenderTargetSize { width, height });
    // On llvmpipe a pooled texture can stay black until the next render (#1243).
    if software_gl {
        queue_render();
    }
}

fn connect_gtk_mpv(
    video_area: &gtk::GLArea,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
) {
    let timing = Rc::new(RefCell::new(None::<GtkPresentationTiming>));
    let sequence = Rc::new(std::cell::Cell::new(0_u64));
    let frame_binding = Rc::new(std::cell::Cell::new((0_u64, -1_i64)));
    let after_paint = Rc::new(RefCell::new(
        None::<(gdk::FrameClock, glib::SignalHandlerId)>,
    ));
    // Only this GLArea's resize handler needs to remember its renderer.
    let software_gl = Rc::new(Cell::new(false));
    let realize_software_gl = Rc::clone(&software_gl);
    let realize_timing = Rc::clone(&timing);
    let realize_binding = Rc::clone(&frame_binding);
    let realize_after_paint = Rc::clone(&after_paint);
    let realize_state = Rc::clone(&state);
    video_area.connect_realize(move |area| {
        area.make_current();
        if let Some(error) = area.error() {
            eprintln!("GTK GLArea error: {error}");
            return;
        }

        let renderer = okp_mpv::current_gl_renderer();
        let plan = mpv_creation_plan(&realize_state, renderer.as_deref());
        realize_software_gl.set(plan.gtk_software_gl);
        if let Some(renderer) = renderer {
            if plan.gtk_software_gl {
                eprintln!("GTK GLArea renderer: {renderer} — applying libmpv software-GL workarounds");
            } else {
                eprintln!("GTK GLArea renderer: {renderer}");
            }
        }

        let Some(mut mpv) = create_configured_mpv(&realize_state, &plan) else {
            return;
        };

        let display = area.display();
        let native_wayland_display = if wayland_vaapi_interop_allowed() {
            let resource = wayland_display_resource(&display);
            if is_wayland_display(display.type_().name()) && resource.is_none() {
                eprintln!(
                    "GDK Wayland native display is unavailable; continuing without zero-copy display interop"
                );
            }
            resource
        } else {
            if is_wayland_display(display.type_().name()) {
                eprintln!(
                    "No accessible DRI render device; omitting Wayland display handle from mpv render context to avoid unsafe VA-API Wayland probe"
                );
            }
            None
        };
        if let Err(error) = mpv.create_render_context(native_wayland_display, false) {
            eprintln!("Failed to create mpv render context: {error}");
            return;
        }
        let redraw = VideoRedrawSignal::new(area, VideoRedrawTarget::GlArea);
        if let Err(error) = install_video_redraw_callback(&mut mpv, &redraw) {
            eprintln!("Failed to install the mpv render update callback: {error}");
            mpv.destroy_render_context();
            return;
        }
        realize_state.borrow_mut().video_redraw = Some(redraw);
        if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
            eprintln!("mpv render context initialized before source load");
        }

        // Start the background event pump: from here on the shell reads playback
        // state from its observed snapshot rather than polling mpv from this
        // (GLib main-context) thread, so the tripwire armed above stays green.
        start_event_pump_for_session(&mut mpv);

        if let Some(recorder) = realize_state.borrow().presentation_recorder.clone() {
            match GtkPresentationTiming::create(area) {
                Ok(probe) => *realize_timing.borrow_mut() = Some(probe),
                Err(reason) => recorder.record_gtk_timing(0, -1, "unavailable",
                    serde_json::json!({"reason": reason})),
            }
            if let Some(clock) = area.frame_clock() {
                let binding = Rc::clone(&realize_binding);
                let probe = Rc::clone(&realize_timing);
                let handler = clock.connect_after_paint(move |clock| {
                    let (seq, counter) = binding.get();
                    if counter == clock.frame_counter() {
                        recorder.record_gtk_timing(seq, counter, "after-paint",
                            serde_json::json!({"actual_presentation": false}));
                    }
                    if let Some(probe) = probe.borrow_mut().as_mut() { probe.drain(&recorder); }
                });
                *realize_after_paint.borrow_mut() = Some((clock, handler));
            }
        }
        {
            let mut state = realize_state.borrow_mut();
            state.mpv = Some(mpv);
            state.text_direction = None; // the new engine follows the text
        }
        schedule_audio_device_restore(&realize_state);
        try_pending_audio_device_restore(&realize_state);
        mark_startup_player_ready(&launch_delivery, &realize_state);
    });

    let resize_state = Rc::clone(&state);
    let resize_software_gl = Rc::clone(&software_gl);
    video_area.connect_resize(move |area, width, height| {
        resize_gtk_gl_area(
            &resize_state,
            width,
            height,
            resize_software_gl.get(),
            || area.queue_render(),
        );
    });

    let render_timing = Rc::clone(&timing);
    let render_state = Rc::clone(&state);
    video_area.connect_render(move |area, _context| {
        area.make_current();
        area.attach_buffers();
        let viewport_size = current_render_target_size();
        let widget_width = area.width();
        let widget_height = area.height();
        let scale_factor = area.scale_factor();
        let mut state = render_state.borrow_mut();
        let target_size = resolve_render_target_size(
            viewport_size,
            state.render_target_size,
            widget_width,
            widget_height,
            scale_factor,
        );
        let recorder = state.presentation_recorder.clone();
        let diagnostic = recorder.as_ref().map(|recorder| {
            let seq = sequence.get().wrapping_add(1);
            sequence.set(seq);
            let counter = area.frame_clock().map(|clock| clock.frame_counter()).unwrap_or(-1);
            let request = render_timing.borrow_mut().as_mut()
                .map(|probe| { probe.drain(recorder); probe.request(seq, counter) });
            frame_binding.set(okp_core::presentation_evidence::gtk_feedback_binding(
                frame_binding.get(), (seq, counter), request));
            recorder.record_gtk_timing(seq, counter, "render-entry", serde_json::json!({
                "feedback_request": request, "surface_scope": "gtk-top-level",
                "avsync": state.mpv.as_ref().and_then(Mpv::observed_avsync),
                "time_pos": state.mpv.as_ref().map(Mpv::observed_playback_state).and_then(|p| p.time_pos),
            }));
            (seq, counter)
        });
        let mut timing_sample = None;
        if let Some(mpv) = state.mpv.as_mut() {
            let result = if diagnostic.is_some() {
                mpv.render_with_timing(target_size.width, target_size.height)
                    .map(|sample| timing_sample = sample)
            } else { mpv.render(target_size.width, target_size.height) };
            if let Err(error) = result { eprintln!("mpv render failed: {error}"); }
        }
        if let Some(recorder) = recorder.as_ref() {
            recorder.record_present(target_size, "gtk-glarea-render");
            if let Some((seq, counter)) = diagnostic {
                let calibration = timing_sample.and_then(|(_, target, engine, before, after)|
                    okp_core::presentation_evidence::calibrate_gtk_target(target, engine, before, after));
                recorder.record_gtk_timing(seq, counter, "render-return", serde_json::json!({
                    "frame_flags": timing_sample.map(|n| n.0),
                    "target_raw_ns": timing_sample.map(|n| n.1),
                    "mpv_time_ns": timing_sample.map(|n| n.2),
                    "monotonic_before_ns": timing_sample.map(|n| n.3),
                    "monotonic_after_ns": timing_sample.map(|n| n.4),
                    "target_monotonic_ns": calibration,
                    "target_status": if calibration.is_some() { "calibrated" } else { "unavailable" },
                }));
            }
        }

        glib::Propagation::Stop
    });

    // Application quit can end the main loop without unrealizing the GLArea.
    // Release protocol objects and flush the writer on both lifecycle paths.
    if let Some(application) = gtk::gio::Application::default() {
        let shutdown_state = Rc::clone(&state);
        let shutdown_timing = Rc::clone(&timing);
        let shutdown_paint = Rc::clone(&after_paint);
        application.connect_shutdown(move |_| {
            finish_gtk_timing(&shutdown_state, &shutdown_timing, &shutdown_paint);
            save_settings_now(&mut shutdown_state.borrow_mut());
            shutdown_state.borrow_mut().resolved_playback.clear();
            shutdown_state.borrow_mut().url_resolver.cancel();
            // The history writer thread has written everything before the process ends.
            let _ = history::report_history_events(shutdown_state.borrow_mut().history.finish());
            shutdown_state.borrow_mut().presentation_recorder.take();
            // In-flight or unconsumed screenshot staging files go with the process.
            shutdown_state.borrow_mut().screenshots.shutdown();
        });
    }
    let unrealize_state = Rc::clone(&state);
    video_area.connect_unrealize(move |area| {
        software_gl.set(false);
        finish_gtk_timing(&unrealize_state, &timing, &after_paint);
        area.make_current();
        let mut state = unrealize_state.borrow_mut();
        if let Some(redraw) = state.video_redraw.take() {
            redraw.disable();
        }
        if let Some(mpv) = state.mpv.as_mut() {
            mpv.destroy_render_context();
        }
    });
    // No fixed-rate tick: libmpv's update callback, playback edges and GTK's own
    // resize handling request every render (#1277).
}

fn finish_gtk_timing(
    state: &Rc<RefCell<PlayerState>>,
    timing: &Rc<RefCell<Option<GtkPresentationTiming>>>,
    after_paint: &Rc<RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>>,
) {
    if let Some((clock, handler)) = after_paint.borrow_mut().take() {
        clock.disconnect(handler);
    }
    if let Some(mut probe) = timing.borrow_mut().take() {
        let recorder = state.borrow().presentation_recorder.clone();
        if let Some(recorder) = recorder.as_ref() {
            probe.drain(recorder);
        }
        let cancelled = probe.finish();
        if let Some(recorder) = recorder {
            recorder.record_gtk_timing(
                0,
                -1,
                "teardown",
                serde_json::json!({"pending_cancelled": cancelled, "pending_after_cleanup": 0}),
            );
        }
    }
}

fn connect_software_mpv(
    video_area: &gtk::DrawingArea,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
) {
    let realize_state = Rc::clone(&state);
    video_area.connect_realize(move |area| {
        let plan = mpv_creation_plan(&realize_state, None);
        let Some(mut mpv) = create_configured_mpv(&realize_state, &plan) else {
            fail_software_renderer(
                &realize_state,
                "libmpv software player initialization failed",
            );
            return;
        };
        if let Err(error) = mpv.create_software_playback_render_context() {
            eprintln!("Failed to create libmpv software render context: {error}");
            fail_software_renderer(
                &realize_state,
                format!("libmpv software render context initialization failed: {error}"),
            );
            return;
        }
        let redraw = VideoRedrawSignal::new(area, VideoRedrawTarget::DrawingArea);
        if let Err(error) = install_video_redraw_callback(&mut mpv, &redraw) {
            mpv.destroy_render_context();
            fail_software_renderer(
                &realize_state,
                format!("libmpv software render update callback failed: {error}"),
            );
            return;
        }
        realize_state.borrow_mut().video_redraw = Some(redraw);
        let format = okp_mpv::software_render_format();
        if realize_state.borrow().renderer_mode == LinuxRendererMode::FlatpakSoftwareNoDri {
            eprintln!(
                "Software renderer: backend=libmpv-software format={format} scene-renderer=cairo"
            );
        } else {
            eprintln!(
                "Software renderer: backend=libmpv-software format={format} video-surface=cairo"
            );
        }
        start_event_pump_for_session(&mut mpv);
        {
            let mut state = realize_state.borrow_mut();
            state.mpv = Some(mpv);
            state.text_direction = None; // the new engine follows the text
        }
        schedule_audio_device_restore(&realize_state);
        try_pending_audio_device_restore(&realize_state);
        mark_startup_player_ready(&launch_delivery, &realize_state);
    });

    let frame = Rc::new(RefCell::new(None::<cairo::ImageSurface>));
    let draw_frame = Rc::clone(&frame);
    let draw_state = Rc::clone(&state);
    let render_failed = Rc::new(Cell::new(false));
    let draw_render_failed = Rc::clone(&render_failed);
    video_area.set_draw_func(move |_, context, width, height| {
        if width <= 0 || height <= 0 || draw_render_failed.get() {
            return;
        }

        let mut frame = draw_frame.borrow_mut();
        let recreate = frame
            .as_ref()
            .is_none_or(|surface| surface.width() != width || surface.height() != height);
        if recreate {
            match cairo::ImageSurface::create(cairo::Format::Rgb24, width, height) {
                Ok(surface) => *frame = Some(surface),
                Err(error) => {
                    draw_render_failed.set(true);
                    fail_software_renderer(
                        &draw_state,
                        format!("software video surface allocation failed: {error}"),
                    );
                    return;
                }
            }
        }

        let surface = frame.as_mut().expect("software surface was created");
        let stride = surface.stride() as usize;
        surface.flush();
        let render_result = match surface.data() {
            Ok(mut pixels) => draw_state
                .borrow_mut()
                .mpv
                .as_mut()
                .map(|mpv| mpv.render_software(width, height, stride, pixels.as_mut()))
                .transpose(),
            Err(error) => {
                draw_render_failed.set(true);
                fail_software_renderer(
                    &draw_state,
                    format!("software video pixel access failed: {error}"),
                );
                return;
            }
        };
        if let Err(error) = render_result {
            draw_render_failed.set(true);
            fail_software_renderer(
                &draw_state,
                format!("libmpv software frame render failed: {error}"),
            );
            return;
        }
        surface.mark_dirty();
        if context.set_source_surface(surface, 0.0, 0.0).is_ok() {
            let _ = context.paint();
        }
        let state = draw_state.borrow();
        if let Some(recorder) = state.presentation_recorder.as_ref()
            && state.mpv.is_some()
        {
            recorder.record_present(
                okp_mpv::RenderTargetSize { width, height },
                "libmpv-software-cairo",
            );
        }
    });

    let unrealize_state = Rc::clone(&state);
    video_area.connect_unrealize(move |_| {
        let mut state = unrealize_state.borrow_mut();
        if let Some(redraw) = state.video_redraw.take() {
            redraw.disable();
        }
        if let Some(mpv) = state.mpv.as_mut() {
            mpv.destroy_render_context();
        }
    });
    // No fixed-rate tick: see connect_gtk_mpv (#1277).
}

/// Route libmpv's render update callback to a coalesced main-thread redraw.
/// libmpv calls it once on installation, which paints the first frame.
fn install_video_redraw_callback(
    mpv: &mut Mpv,
    redraw: &VideoRedrawSignal,
) -> Result<(), okp_mpv::MpvError> {
    // SAFETY: the context is a leaked strong reference that outlives the engine,
    // and the trampoline only schedules main-thread work.
    unsafe {
        mpv.set_render_update_callback(
            Some(video_redraw_trampoline),
            redraw.leak_callback_context(),
        )
    }
}

/// Whether an engine event can follow mpv's DMA-BUF video output adding or
/// replacing its subsurface under the native embed parent (#771).
///
/// Adding a subsurface is double-buffered on its parent, so mpv's video stays
/// unmapped until the parent commits again. The VO is created and configured
/// before libmpv reports a video reconfig, and a playback restart follows the
/// first frame, so committing on either edge maps the video even when no GTK
/// surface layout arrives after the VO started.
pub(crate) fn event_needs_embed_parent_commit(event: &okp_mpv::MpvEvent) -> bool {
    matches!(
        event,
        okp_mpv::MpvEvent::VideoReconfig { .. } | okp_mpv::MpvEvent::PlaybackRestart { .. }
    )
}

/// Commit the native embed parent so mpv's pending subsurface requests apply.
/// Only the DMA-BUF output embeds a subsurface there; GTK thread only.
pub(crate) fn commit_native_embed_parent(state: &PlayerState) {
    if state
        .mpv
        .as_ref()
        .is_some_and(okp_mpv::Mpv::uses_wayland_dmabuf)
        && let Some(plane) = state.native_video_plane.as_ref()
    {
        plane.commit_embed_parent();
    }
}

/// Draw what the engine has now, on whichever surface the video is. Between two files that is nothing,
/// and the surface would become black: a film that repeats would flash.
pub(crate) fn render_picture_again(state: &PlayerState) {
    request_video_redraw(state);
    if let Some(render_loop) = state.native_render_loop.as_ref() {
        render_loop.request_render();
    }
}

/// Ask the GtkGLArea / software video area for one fresh render. A no-op on the
/// native Wayland path, which has its own render loop.
pub(crate) fn request_video_redraw(state: &PlayerState) {
    if let Some(redraw) = state.video_redraw.as_ref() {
        redraw.request();
    }
}

pub(crate) fn fail_software_renderer(state: &Rc<RefCell<PlayerState>>, detail: impl Into<String>) {
    let detail = detail.into();
    eprintln!("Software renderer unavailable: {detail}");
    if let Some(mpv) = state.borrow().mpv.as_ref()
        && let Err(error) = mpv.stop()
    {
        eprintln!("Failed to stop playback after software renderer failure: {error}");
    }
    let mut state = state.borrow_mut();
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.last_load_diagnostic = Some(
        if state.renderer_mode == LinuxRendererMode::FlatpakSoftwareNoDri {
            PlaybackFailureDiagnostic::flatpak_dri_unavailable(detail)
        } else {
            PlaybackFailureDiagnostic::software_renderer_unavailable(detail)
        },
    );
}

fn create_configured_mpv(state: &Rc<RefCell<PlayerState>>, plan: &MpvCreationPlan) -> Option<Mpv> {
    let (mpv, source) = create_regular_mpv(plan)?;
    arm_hwdec_guard(state, source);
    Some(finish_configured_mpv(state, mpv))
}

fn create_configured_native_mpv(
    state: &Rc<RefCell<PlayerState>>,
    target: Option<okp_mpv::WaylandDmabufTarget>,
    size: okp_mpv::RenderTargetSize,
    scale: i32,
) -> Option<Mpv> {
    let plan = mpv_creation_plan(state, None);
    let presentation_log = state.borrow().presentation_recorder.is_some();
    if let Some(target) = target {
        let attempt = Mpv::try_new_with_wayland_dmabuf(
            &plan.primary.value,
            &plan.raw_options,
            target.clone(),
            size,
            scale,
            presentation_log,
        );
        match attempt {
            Ok(Some(mpv)) => {
                arm_hwdec_guard(state, plan.primary.source);
                return Some(finish_configured_mpv(state, mpv));
            }
            Ok(None) => {}
            Err(error) if plan.raw_options != plan.fallback_options => {
                eprintln!(
                    "Failed to create the Wayland DMA-BUF player with custom mpv.conf options: {error}; retrying without them"
                );
                // Drop the escape hatch's `hwdec` with the rest of its options:
                // an unusable value there must not take the player down with it.
                match Mpv::try_new_with_wayland_dmabuf(
                    &plan.fallback.value,
                    &plan.fallback_options,
                    target,
                    size,
                    scale,
                    presentation_log,
                ) {
                    Ok(Some(mpv)) => {
                        arm_hwdec_guard(state, plan.fallback.source);
                        return Some(finish_configured_mpv(state, mpv));
                    }
                    Ok(None) => {}
                    Err(error) => eprintln!(
                        "Wayland DMA-BUF initialization failed: {error}; using the OpenGL render API"
                    ),
                }
            }
            Err(error) => eprintln!(
                "Wayland DMA-BUF initialization failed: {error}; using the OpenGL render API"
            ),
        }
    }

    create_configured_mpv(state, &plan)
}

/// Arm this engine's hardware-decode guard with the provenance of the `hwdec`
/// value the engine was actually created with — which is not always the one
/// first asked for, when a fallback had to be taken.
fn arm_hwdec_guard(state: &Rc<RefCell<PlayerState>>, source: hwdec_policy::HwdecSource) {
    state.borrow_mut().hwdec_guard = Some(HwdecGuard::new(source));
}

/// Everything a new engine needs to choose its decoder.
struct MpvCreationPlan {
    /// Whether the current GLArea needs a fresh frame after resizing.
    gtk_software_gl: bool,
    /// What to ask mpv for first.
    primary: HwdecPlan,
    /// What to ask for if the escape-hatch options have to be dropped. Computed
    /// without the raw override, so an unusable `hwdec` in the user's mpv.conf
    /// cannot take the retry down with it as well.
    fallback: HwdecPlan,
    raw_options: Vec<(String, String)>,
    /// User mpv.conf options without renderer-injected software-GL defaults.
    user_options: Vec<(String, String)>,
    /// Renderer defaults survive retries that discard the user's mpv.conf.
    fallback_options: Vec<(String, String)>,
}

/// The `hwdec` values and raw mpv.conf options for a new engine.
///
/// The automatic value names zero-copy decoders explicitly and ends at `no`, so
/// mpv can never resolve it to a copy-back backend; on the legacy-`radeon`
/// stack of issue #675 `auto-safe` resolved to `vaapi-copy` and playback ran at
/// 0.02x realtime. Renderer policy and the raw mpv.conf escape hatch still
/// overrule it, in that order.
///
/// Only GtkGLArea supplies a renderer, from the context it just made current.
/// Native Wayland and libmpv software output can share the same player state.
fn mpv_creation_plan(
    state: &Rc<RefCell<PlayerState>>,
    gtk_renderer: Option<&str>,
) -> MpvCreationPlan {
    let screener = Mpv::option_screener()
        .inspect_err(|error| {
            eprintln!("Could not screen custom mpv.conf options: {error}; passing them unchecked")
        })
        .ok();
    mpv_creation_plan_with(state, gtk_renderer, |option| {
        screener.as_ref().map_or(Ok(()), |screener| {
            screener.check(&option.name, &option.value)
        })
    })
}

/// [`mpv_creation_plan`] with the per-option engine check supplied by the caller.
fn mpv_creation_plan_with(
    state: &Rc<RefCell<PlayerState>>,
    gtk_renderer: Option<&str>,
    engine_check: impl FnMut(&okp_core::raw_mpv_config::RawMpvOption) -> Result<(), String>,
) -> MpvCreationPlan {
    let gtk_software_gl =
        gtk_renderer.is_some_and(okp_core::linux_renderer::is_software_gl_renderer);
    let plan = {
        let mut state = state.borrow_mut();
        let report = okp_core::raw_mpv_config::screen_raw_mpv_config(
            state.settings.raw_mpv_config(),
            engine_check,
        );
        for line in report.log_lines() {
            eprintln!("{line}");
        }
        state.mpv_conf_startup_problem = report.status_text();
        state.pending_mpv_conf_notice = report.user_notice();
        let user_options = report.options();
        let raw_options =
            okp_core::linux_renderer::merge_software_gl_mpv_options(&user_options, gtk_software_gl);
        let fallback_options =
            okp_core::linux_renderer::merge_software_gl_mpv_options(&[], gtk_software_gl);
        let renderer_override = state.renderer_mode.mpv_hwdec_override();
        MpvCreationPlan {
            gtk_software_gl,
            primary: state.settings.hwdec_plan(renderer_override, &raw_options),
            fallback: state
                .settings
                .hwdec_plan(renderer_override, &fallback_options),
            raw_options,
            user_options,
            fallback_options,
        }
    };
    eprintln!(
        "Hardware decoding policy: hwdec={} source={:?}",
        plan.primary.value, plan.primary.source
    );
    plan
}

/// The escape-hatch options this install hands the engine, line by line: a
/// line the policy refuses is skipped and the rest still apply, exactly as the
/// startup screen does. Engine-level refusals are reported once, at startup,
/// by [`mpv_creation_plan`].
pub(crate) fn configured_raw_mpv_options(
    settings: &settings::SettingsStore,
) -> Vec<(String, String)> {
    okp_core::raw_mpv_config::screen_raw_mpv_config(settings.raw_mpv_config(), |_| Ok(())).options()
}

/// What the viewer is told once after the start: about a settings file that could not be used,
/// or else about its mpv.conf.
pub(crate) fn take_startup_notice(state: &Rc<RefCell<PlayerState>>) -> Option<String> {
    let notice = state.borrow_mut().settings.take_notice();
    notice
        .map(str::to_owned)
        .or_else(|| take_mpv_conf_notice(state))
}

/// Show the mpv.conf startup notice once.
pub(crate) fn take_mpv_conf_notice(state: &Rc<RefCell<PlayerState>>) -> Option<String> {
    state.borrow_mut().pending_mpv_conf_notice.take()
}

/// Give hardware decoding back when the running engine shows the issue #675
/// stall signature, and say so in the application log.
///
/// Runs on the ordinary poll tick, so it costs one already-collected
/// diagnostics snapshot per tick and no extra engine round-trip.
pub(crate) fn enforce_hwdec_policy(
    state: &Rc<RefCell<PlayerState>>,
    playback: Option<PlaybackState>,
) {
    restore_hwdec_for_new_source(state);
    let Some((playback, media_time)) =
        playback.and_then(|playback| playback.time_pos.map(|time_pos| (playback, time_pos)))
    else {
        // No media clock yet (idle, or still loading): the previous span says
        // nothing about what is playing now.
        if let Some(guard) = state.borrow_mut().hwdec_guard.as_mut() {
            guard.reset_measurement();
        }
        return;
    };

    let demotion = {
        let mut state = state.borrow_mut();
        let Some(diagnostics) = state
            .mpv
            .as_ref()
            .map(|mpv| mpv.observed_playback_diagnostics())
        else {
            return;
        };
        let sample = PlaybackSample {
            monotonic_ns: monotonic_ns(),
            media_time,
            paused: playback.paused,
            awaiting_data: diagnostics.core_idle || diagnostics.paused_for_cache,
            speed: playback.speed.unwrap_or(1.0),
            decoder_drops: diagnostics.decoder_drops,
            vo_drops: diagnostics.vo_drops,
        };
        let Some(guard) = state.hwdec_guard.as_mut() else {
            return;
        };
        let hwdec = diagnostics.hwdec_current;
        let demotion = guard.observe(sample, hwdec.as_deref());
        if demotion.is_none() && crate::av1_choice::leaves(&mut state, hwdec.as_deref()) {
            return;
        }
        demotion
    };

    let Some(demotion) = demotion else {
        return;
    };
    eprintln!("{}", demotion.log_message());
    let applied = state
        .borrow()
        .mpv
        .as_ref()
        .map(|mpv| mpv.set_hwdec(hwdec_policy::HWDEC_OFF));
    match applied {
        Some(Ok(())) => {}
        // The engine kept the bad backend, so the guard must stay armed rather
        // than treat this session as already corrected.
        Some(Err(error)) => {
            eprintln!("Failed to demote hardware decoding: {error}; will retry");
            if let Some(guard) = state.borrow_mut().hwdec_guard.as_mut() {
                guard.demotion_failed();
            }
        }
        None => {
            if let Some(guard) = state.borrow_mut().hwdec_guard.as_mut() {
                guard.demotion_failed();
            }
        }
    }
}

/// Give a newly opened source the hardware decoder that a stall in an earlier
/// one took away (#1706).
fn restore_hwdec_for_new_source(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    let PlayerState {
        hwdec_guard: Some(guard),
        mpv: Some(mpv),
        source_generation,
        ..
    } = &mut *state
    else {
        return;
    };
    if !guard.begin_source(*source_generation) {
        return;
    }
    let hwdec = hwdec_policy::zero_copy_hwdec(okp_core::app::Platform::Linux);
    match mpv.set_hwdec(hwdec) {
        Ok(()) => eprintln!("Hardware decoding restored for the next source: hwdec={hwdec}"),
        Err(error) => {
            eprintln!("Failed to restore hardware decoding: {error}");
            guard.restore_failed();
        }
    }
}

/// Create the engine, giving back the provenance of the `hwdec` value it ended
/// up with.
///
/// The retry deliberately falls back to `plan.fallback`, not to the value that
/// just failed: the escape hatch may be what made creation fail, and dropping
/// its options while keeping its `hwdec` would fail again and leave the user
/// with no player at all.
fn create_regular_mpv(plan: &MpvCreationPlan) -> Option<(Mpv, hwdec_policy::HwdecSource)> {
    create_regular_mpv_with(plan, Mpv::new_with_options)
}

fn create_regular_mpv_with<T, E: std::fmt::Display>(
    plan: &MpvCreationPlan,
    mut create: impl FnMut(&str, &[(String, String)]) -> Result<T, E>,
) -> Option<(T, hwdec_policy::HwdecSource)> {
    let mut attempt = |hwdec: &str, options: &[(String, String)]| {
        create(hwdec, options)
            .inspect_err(|error| eprintln!("Failed to create mpv with hwdec={hwdec}: {error}"))
            .ok()
    };
    if let Some(mpv) = attempt(&plan.primary.value, &plan.raw_options) {
        return Some((mpv, plan.primary.source));
    }
    if plan.raw_options != plan.fallback_options {
        eprintln!("Retrying mpv without custom mpv.conf options");
        if let Some(mpv) = attempt(&plan.fallback.value, &plan.fallback_options) {
            return Some((mpv, plan.fallback.source));
        }
    }

    // Disabling hardware decoding does not change the GL renderer.
    let mut source = plan.fallback.source;
    if plan.fallback.value != hwdec_policy::HWDEC_OFF {
        source = hwdec_policy::HwdecSource::RendererForced;
        if let Some(mpv) = attempt(hwdec_policy::HWDEC_OFF, &plan.fallback_options) {
            return Some((mpv, source));
        }
    }
    // Keep a bare CPU startup for libmpv builds that reject a GL option.
    if plan.fallback_options.is_empty() {
        return None;
    }
    if !plan.user_options.is_empty() {
        eprintln!("Retrying mpv with user mpv.conf options only");
        if let Some(mpv) = attempt(hwdec_policy::HWDEC_OFF, &plan.user_options) {
            return Some((mpv, source));
        }
    }
    eprintln!("Retrying mpv without software GL defaults");
    attempt(hwdec_policy::HWDEC_OFF, &[]).map(|mpv| (mpv, source))
}

pub(crate) fn finish_configured_mpv(state: &Rc<RefCell<PlayerState>>, mpv: Mpv) -> Mpv {
    let (subtitle_scale, subtitle_position, subtitle_style) = {
        let state = state.borrow();
        (
            state.settings.subtitle_scale(),
            state.settings.subtitle_position(),
            state.settings.subtitle_style(),
        )
    };
    state
        .borrow_mut()
        .resolved_playback
        .configure(&mpv, &thumbnails::cache_base());
    mpv.mark_ui_thread();
    let per_file = okp_core::hand_picked_tracks::PER_FILE_OPTIONS;
    if let Err(error) = mpv.reset_with_each_file(per_file) {
        eprintln!("Tracks and delays will carry into the next file: {error}");
    }
    let saved_volume = state.borrow().settings.volume();
    if let Err(error) = mpv.set_volume(saved_volume) {
        eprintln!("Failed to restore saved volume: {error}");
    }
    let video_adjustments = state.borrow().settings.video_adjustments();
    if let Err(error) = mpv.set_video_adjustments(
        video_adjustments.brightness,
        video_adjustments.contrast,
        video_adjustments.saturation,
        video_adjustments.gamma,
    ) {
        eprintln!("Failed to restore video adjustments: {error}");
    }
    let audio_normalization = state.borrow().settings.audio_normalization_enabled();
    if let Err(error) = mpv.set_audio_normalization(audio_normalization) {
        eprintln!("Failed to restore audio normalization: {error}");
    }
    let downmix_surround = state.borrow().settings.downmix_surround_to_stereo_enabled();
    if let Err(error) = mpv.set_downmix_surround_to_stereo(downmix_surround) {
        eprintln!("Failed to restore surround downmix: {error}");
    }
    if let Err(error) = mpv.set_subtitle_scale(subtitle_scale) {
        eprintln!("Failed to restore subtitle size: {error}");
    }
    if let Err(error) = mpv.set_subtitle_position(subtitle_position as f64) {
        eprintln!("Failed to restore subtitle position: {error}");
    }
    if let Err(error) = mpv.set_subtitle_style(subtitle_style.options) {
        eprintln!("Failed to restore subtitle style: {error}");
    }
    let settings = &state.borrow().settings;
    if let Some(languages) = settings.subtitle_default_language()
        && !names_subtitle_language(settings)
        && let Err(error) = mpv.set_subtitle_language_preference(&languages)
    {
        eprintln!("Failed to restore the subtitle language: {error}");
    }
    mpv
}

/// The languages that subtitles are chosen by after the last choice of the viewer, if there are any.
pub(crate) fn subtitle_languages(settings: &settings::SettingsStore) -> Option<String> {
    if !names_subtitle_language(settings) {
        return settings.subtitle_default_language();
    }
    // The last one counts, as in the engine.
    let mut options = configured_raw_mpv_options(settings).into_iter().rev();
    let named = options.find(|(name, _)| name.eq_ignore_ascii_case("slang"));
    named.map(|(_, languages)| languages)
}

/// The viewer's own mpv.conf names the languages, and it is stronger than Settings.
pub(crate) fn names_subtitle_language(settings: &settings::SettingsStore) -> bool {
    let options = configured_raw_mpv_options(settings);
    let mut names = options.iter().map(|(name, _)| name.to_ascii_lowercase());
    names.any(|name| name == "slang" || name.starts_with("slang-"))
}

pub(crate) fn apply_launch_args(
    state: &Rc<RefCell<PlayerState>>,
    launch_args: &LaunchArgs,
) -> bool {
    if launch_args.has_payload() {
        eprintln!(
            "Launch request: {} item(s), {} playlist(s), {} subtitle(s)",
            launch_args.items.len(),
            launch_args.playlists.len(),
            launch_args.subtitles.len()
        );
    }

    if launch_args.has_media_payload() {
        crate::load_steps::log_load_step("launch-applied");
        if launch_args.items.is_empty()
            && let Some(path) = launch_args.playlists.first()
        {
            return read_m3u_for_open(
                state,
                path.clone(),
                Some(launch_args.directives),
                launch_args.subtitles.clone(),
                None,
            );
        }
        state.borrow_mut().next_launch_directives = Some(launch_args.directives);
    }

    let loaded = load_launch_args(state, launch_args);
    if !loaded {
        state.borrow_mut().next_launch_directives = None;
    }
    let subtitles_loaded = apply_launch_subtitles(state, &launch_args.subtitles);
    loaded || subtitles_loaded
}

pub(crate) fn load_launch_args(state: &Rc<RefCell<PlayerState>>, launch_args: &LaunchArgs) -> bool {
    match launch_args.items.as_slice() {
        [PlaylistItem::Local(path)] => {
            load_media_path(state, path.clone());
            true
        }
        [PlaylistItem::Url(url)] => {
            load_media_url(state, url.clone());
            true
        }
        [] => false,
        items => play_list(state, items.to_vec()),
    }
}

pub(crate) fn apply_launch_subtitles(
    state: &Rc<RefCell<PlayerState>>,
    subtitles: &[PathBuf],
) -> bool {
    let mut applied = false;
    for path in subtitles {
        if load_subtitle_path(state, path.clone()) {
            applied = true;
        } else if !has_loaded_media(state) {
            let mut state = state.borrow_mut();
            if !state
                .pending_subtitles
                .iter()
                .any(|existing| existing.path() == path)
            {
                defer_subtitle(
                    &mut state,
                    subtitle_import::ExternalSubtitleImport::local(path.clone()),
                );
            }
        }
    }
    applied
}

pub(crate) fn connect_state_poll(
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    controls: Controls,
    context: StatePollContext,
) {
    let window = window.clone();
    let status_toast = controls.status_toast.clone();
    let StatePollContext {
        updating_seek,
        chrome,
        compact_mode,
        window_chrome,
        root_surface,
        subtitle_position_snapshot,
        empty_surface,
        lyrics_surface,
        media_state_overlay,
        skip_intro,
        window_bounds,
        mpris_snapshot,
        mpris_signals,
    } = context;
    // Whether the previous poll had media, so the return to idle can be recognised as an
    // edge instead of a state.
    let playing_media = Cell::new(false);
    let last_poll_started = Cell::new(None);
    // Edges libmpv does not announce through its update callback (#1277).
    let mut redraw_edges = VideoRedrawEdges::default();
    let mut playback_poster_cache = PlaybackPosterCache::default();
    let shown_open_serial = Rc::new(Cell::new(state.borrow().player_open_serial));
    let disk_poll = {
        let state_ref = Rc::downgrade(&state);
        let empty_surface = empty_surface.clone();
        let shown_open_serial = Rc::clone(&shown_open_serial);
        let status_toast = status_toast.clone();
        crate::playlist_ops::wake_for_playlist_disk(
            &glib::MainContext::default(),
            &state,
            move |outcome| {
                if let Some(message) = outcome.toast {
                    status_toast.show(message);
                }
                if let Some(state) = state_ref.upgrade() {
                    bring_player_forward(&state, &empty_surface, &shown_open_serial);
                }
            },
        )
    };
    window.connect_destroy(move |_| disk_poll.abort());
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let recorder = state.borrow().presentation_recorder.clone();
        let started_ns = recorder.as_ref().map(|recorder| {
            let now = monotonic_ns();
            if let Some(previous) = last_poll_started.replace(Some(now)) {
                recorder.record_slow_gtk_section("state-poll-gap", previous);
            }
            now
        });
        bring_player_forward(&state, &empty_surface, &shown_open_serial);
        let auto_fit_dimensions = drain_mpv_events(&state, &status_toast);
        if let Some(message) = poll_url_resolution(&state) {
            status_toast.show(&message);
        }
        poll_replay_cache(&state, &status_toast);
        if !save_due_settings(&mut state.borrow_mut(), Instant::now()) {
            status_toast.show("Could not save settings");
        }
        if let Some(message) = take_startup_notice(&state) {
            status_toast.show(&message);
        }
        refresh_history(&state);
        let poster_changed = poll_url_posters(&state);
        if history::report_history_events(state.borrow_mut().history.poll_events())
            || poster_changed
        {
            // The session history changed what Welcome and History list.
            empty_surface.mark_stale();
        }
        drain_wayland_presentation_feedback(&state);
        apply_pending_nfo_titles(&state);
        crate::queue_resume::poll_queue_resume_beside(&state, &empty_surface);
        if let Some(message) = poll_playlist(&state).toast {
            status_toast.show(message);
        }
        crate::playlist_ops::sync_round(&state, Instant::now());
        sync_queue_prefetch(&state);
        // Only a loaded source may size the window. libmpv can still publish a dimension
        // payload for a source that has just been retired, and taking it used to arm a fit
        // that fired after the return to idle - re-fitting the window to media that is no
        // longer on screen, on top of the geometry the return had just restored (#716).
        let source_loaded = has_loaded_media(&state);
        if source_loaded {
            observe_initial_window_fit(&state, auto_fit_dimensions);
        }
        // Startup payload delivery is gated on the map edge, so initial fitting uses an
        // already-visible toplevel with compositor context. Wayland may publish desktop-wide
        // configure bounds before its output-enter event; retain the one-shot request until the
        // bounds can be tied to one monitor instead of consuming a spanning fit. Fullscreen and
        // maximized loads still consume their deliberate no-resize skip immediately. A page in front
        // of the media keeps its size: the fit comes with the media.
        if source_loaded
            && env::var_os("OKP_WINDOW_SIZE").is_none()
            && let Some(request) = take_window_fit_when_placed(
                &window,
                &window_bounds,
                &state,
                empty_surface.is_browsing_overlay(),
            )
        {
            fit_player_window_to_video(
                &window,
                &state,
                &window_bounds,
                request.video,
                PlayerWindowFitRequest::Initial,
            );
        }
        drain_screenshot_jobs(&state, &status_toast);
        try_pending_audio_device_restore(&state);

        let playback = state
            .borrow()
            .mpv
            .as_ref()
            .map(|mpv| mpv.observed_playback_state());
        if let Some(playback) = playback {
            let state = state.borrow();
            if let (Some(recorder), Some(mpv)) =
                (state.presentation_recorder.as_ref(), state.mpv.as_ref())
            {
                recorder.record_playback(playback, mpv.observed_playback_diagnostics());
            }
        }
        enforce_hwdec_policy(&state, playback);
        if let Some(light) = state.borrow().mpv.as_ref().and_then(Mpv::follow_video_load) {
            eprintln!("Heavy video, light scaling: {light}");
        }
        run_presentation_exercise(&state, playback);
        let playback = poll_presented_playback(&state, playback);
        let has_media = has_loaded_media(&state);
        // The window belongs to the idle surface again the moment the media that resized it
        // is gone, so give back the geometry that media borrowed (#716). This runs on the
        // edge out of playback rather than on every idle poll, so a window the user resizes
        // while already idle is left alone.
        let left_playback = playing_media.replace(has_media) && !has_media;
        let paused = playback.is_some_and(|playback| playback.paused);
        let cover = state.borrow().picture_cover.clone();
        if let Some(cover) = cover {
            cover.follow(&state.borrow());
        }
        if redraw_edges.observe(has_media, paused) {
            request_video_redraw(&state.borrow());
        }
        // Compact mode auto-exits later in this same poll, so a restore deferred for it is
        // retried on the polls that follow rather than being lost with the edge that raised it.
        let restore_still_pending = !has_media && state.borrow().pre_playback_geometry.is_pending();
        if left_playback || restore_still_pending {
            restore_idle_window_geometry(&window, &state, &window_bounds);
        }
        sync_native_video_background(&window, &root_surface, has_media);
        let seek_preview = env::var_os("OKP_OPEN_SEEK_PREVIEW_ON_STARTUP").is_some();
        let command_preview = env::var_os("OKP_OPEN_MORE_POPOVER_ON_STARTUP").is_some();
        let volume_preview = env::var_os("OKP_VOLUME_PREVIEW").is_some();
        let transport_steps = [-1, 1].map(|way| transport_step(&state.borrow(), way));
        crate::music_lane::sync_loaded(&state, has_media);
        let (music_owns, music_parked, parked_video) = {
            let state = state.borrow();
            let owns = has_media
                && state.lanes.is_loaded()
                && state.lanes.active() == okp_core::media_lanes::MediaLane::Music;
            let parked = crate::music_lane::parked_summary(&state);
            let music_parked = parked
                .as_ref()
                .is_some_and(|(lane, _, _)| *lane == okp_core::media_lanes::MediaLane::Music);
            let parked_video = parked
                .filter(|(lane, _, _)| *lane == okp_core::media_lanes::MediaLane::Video)
                .map(|(_, title, position)| (title, position));
            (owns, music_parked, parked_video)
        };
        empty_surface.sync_music_lanes(music_owns, music_parked, parked_video);
        // The Music lane and the browse pages own the window: the video's transport hides as
        // it does on an idle Home, while the window controls stay.
        let surface_owns_window = has_media && (music_owns || empty_surface.is_browsing_overlay());
        {
            // The transport only counts media the video owns.
            let has_media = has_media && !surface_owns_window;
            chrome.set_has_media(has_media || seek_preview || command_preview || volume_preview);
        }
        let (media_title, active_chapter) = if has_media {
            let state = state.borrow();
            let base = current_media_title(&state);
            let chapter = playback
                .and_then(|playback| playback.time_pos)
                .and_then(|position| {
                    let times = state
                        .chapters_snapshot
                        .iter()
                        .map(|chapter| chapter.time)
                        .collect::<Vec<_>>();
                    chapter_math::current_index(&times, position, chapter_math::DEFAULT_EPSILON)
                        .and_then(|index| {
                            state
                                .chapters_snapshot
                                .get(index)
                                .and_then(|chapter| chapter.title.as_deref())
                                .map(str::trim)
                                .filter(|title| !title.is_empty())
                                .map(|title| (index + 1, title.to_owned()))
                        })
                });
            (base, chapter)
        } else {
            (String::new(), None)
        };
        compact_mode.update(has_media, playback, &media_title);
        let mut docked_chapter = String::new();
        let docked_poster;
        {
            let state_ref = state.borrow();
            controls
                .osc_bar
                .set_show_prev_next(transport_steps[1].is_some());
            let title_display = if media_title.is_empty() {
                "OK Player".to_owned()
            } else {
                media_title.clone()
            };
            controls.media_title_label.set_text(&title_display);
            let meta_display = if let Some((number, ref chapter_title)) = active_chapter {
                format!("Chapter {number} · {chapter_title}")
            } else if let Some(dims) = state_ref.current_video_dimensions {
                if dims.height >= 2000 || dims.width >= 3800 {
                    "4K".to_owned()
                } else if dims.height >= 1000 || dims.width >= 1900 {
                    "1080p".to_owned()
                } else if dims.height >= 700 || dims.width >= 1200 {
                    "720p".to_owned()
                } else {
                    format!("{}p", dims.height)
                }
            } else if state_ref.current_url.is_some() {
                "Stream".to_owned()
            } else {
                String::new()
            };
            controls.media_meta_label.set_text(&meta_display);
            controls
                .media_meta_label
                .set_visible(!meta_display.is_empty());
            // The top strip names the media; the transport below keeps only controls.
            window_chrome.set_media(&media_title, &meta_display);
            if active_chapter.is_some() {
                docked_chapter.clone_from(&meta_display);
            }

            docked_poster = playback_poster_cache.resolve(
                has_media,
                state_ref.source_generation,
                thumbnails::posters_finished(),
                poster_changed,
                || {
                    let rows = state_ref.history.welcome_shelf(16);
                    if let okp_core::recents_shelf::WelcomeShelf::Items(items) = rows {
                        items
                            .iter()
                            .find(|item| {
                                item.source().is_current(
                                    state_ref.current_file.as_deref(),
                                    state_ref.current_url.as_deref(),
                                )
                            })
                            .cloned()
                    } else {
                        None
                    }
                },
            );
            let texture = playback_poster_cache.texture.as_ref();
            if controls.media_thumb_picture.paintable().as_ref()
                != texture.map(|texture| texture.upcast_ref())
            {
                controls.media_thumb_picture.set_paintable(texture);
                controls.media_thumb_picture.set_visible(texture.is_some());
                controls
                    .media_thumb_overlay
                    .set_visible(texture.is_some() && !controls.osc_bar.has_css_class("is-narrow"));
            }
        }
        if has_media {
            let lift = if chrome.is_revealed() {
                okp_core::subtitle_lift::for_surface(
                    f64::from(window.height()),
                    OSC_CLEARANCE_DIP,
                    OSC_SUBTITLE_LIFT_PERCENT,
                )
            } else {
                0.0
            };
            let base_position = state.borrow().settings.subtitle_position() as f64;
            let subtitle_position = okp_core::subtitle_lift::apply_to_position(base_position, lift);
            if let Some(mpv) = state.borrow().mpv.as_ref() {
                sync_playback_subtitle_position(
                    mpv,
                    &subtitle_position_snapshot,
                    subtitle_position,
                    recorder.as_deref(),
                );
            }
        } else {
            subtitle_position_snapshot.set(None);
        }
        let song = music_owns.then(|| empty_surface.music.chip()).flatten();
        if poster_changed {
            state.borrow_mut().now_playing.invalidate_link_poster();
        }
        now_playing::refresh(&state, has_media, song.as_ref(), docked_poster.as_deref());
        {
            let state = state.borrow();
            update_mpris_snapshot(&mpris_snapshot, &mpris_signals, &state, playback);
        }
        sync_ab_loop_state(&state, has_media);
        if has_media {
            empty_surface.clear_preview_substrate();
        }
        let failed = state.borrow().media_load_state == network_media::MediaLoadState::Failed;
        let idle_surface_hidden = has_media || failed || lyrics_surface.is_preview_frozen();
        let browsing_overlay = has_media && empty_surface.is_browsing_overlay();
        let showing_video = has_media && !browsing_overlay;
        if showing_video {
            root_surface.add_css_class("has-video-scrim");
        } else {
            root_surface.remove_css_class("has-video-scrim");
        }
        // A picture is the backdrop while it shows, whatever the palette: the chrome over
        // it is always the dark glass, so it stays legible on any frame.
        sync_root_theme_classes(&root_surface, showing_video, idle_theme_is_dark());
        set_browse_action_enabled(&window, showing_video && !compact_mode.is_active());
        let video_chip = (browsing_overlay && !music_owns && !media_title.is_empty()).then(|| {
            crate::top_bar::ChipModel {
                title: &media_title,
                position: playback
                    .and_then(|playback| playback.time_pos)
                    .unwrap_or(0.0),
                duration: playback
                    .and_then(|playback| playback.duration)
                    .unwrap_or(0.0),
                paused: playback.is_some_and(|playback| playback.paused),
                audio: false,
                texture: playback_poster_cache
                    .texture
                    .as_ref()
                    .map(|texture| (texture, playback_poster_cache.texture_key.as_str())),
                sleeve: None,
                tooltip: "Return to video",
            }
        });
        empty_surface.sync_now_chip(video_chip);
        // Welcome/History owns its poster controller only while it owns the window. Continuing
        // to refresh it behind loading or playback can leave ffmpeg work (and its pipes) alive
        // through a local open and the following EOF transition.
        if idle_surface_hidden && !browsing_overlay {
            thumbnails::suspend_poster_generation();
            // Rebuilt when it owns the window again: poster work restarts from there.
            empty_surface.mark_stale();
        } else {
            empty_surface.refresh_when_stale(&window, &state, Rc::clone(&status_toast));
        }
        // Hide the welcome surface behind an active lyrics preview so the fixture reads cleanly;
        // in production the loaded audio already hides it (`is_preview_frozen` stays false).
        empty_surface.set_has_media(idle_surface_hidden);
        // The canvas layers stay off the pages: an album's lyrics belong to Now Playing, and a
        // page over a song or a film must keep its content and its clicks.
        let canvas_layers = current_canvas_layers(
            &state,
            &empty_surface,
            compact_mode.is_active(),
            has_media,
            playback,
        );
        lyrics_surface.update(&state, canvas_layers.lyrics);
        // The browsing surface provides its own navigation.
        if surface_owns_window && controls.side_panel_user_visible.get() {
            set_side_panel_user_visible(
                &controls.up_next_revealer,
                &controls.side_panel_fade_revealer,
                &controls.chapters_button,
                &controls.side_panel_user_visible,
                &controls.side_panel_pinned,
                &chrome,
                false,
            );
        }
        drain_thumbnail_events(&controls, &state);
        update_up_next_panel(&controls, &state, &chrome);
        let jump_dot = controls.jump_ahead.update(
            &state,
            chrome.is_revealed() && !surface_owns_window && !compact_mode.is_active(),
        );
        controls.timeline_rail.set_jump_dot(jump_dot);
        skip_intro.update(
            showing_video && !surface_owns_window && !compact_mode.is_active(),
            window.height(),
            state.borrow().settings.subtitle_position() as f64,
        );

        let can_pause_page = crate::queue_resume::can_pause_play_on_page(&state.borrow());
        if let Some(playback) = playback {
            try_pending_subtitles(&state);
            let load_state = state.borrow().media_load_state;
            chrome.set_auto_hide_enabled(
                has_media
                    && !surface_owns_window
                    && load_state == network_media::MediaLoadState::Playing
                    && !playback.paused,
            );

            let duration = playback.duration.unwrap_or(0.0).max(0.0);
            let raw_time = playback.time_pos.unwrap_or(0.0).max(0.0);
            let time_pos = if duration > 0.0 {
                raw_time.min(duration)
            } else {
                raw_time
            };
            try_pending_resume(&state, duration);

            controls
                .play_button
                .set_sensitive(has_media || can_pause_page);
            controls.subtitle_button.set_sensitive(has_media);
            controls.audio_button.set_sensitive(has_media);
            controls.speed_button.set_sensitive(has_media);
            sync_transport_buttons(
                &controls.previous_button,
                &controls.next_button,
                transport_steps,
            );
            controls.chapters_button.set_sensitive(has_media);
            controls.screenshot_button.set_sensitive(has_media);
            controls.media_info_button.set_sensitive(has_media);
            controls.fullscreen_button.set_sensitive(has_media);
            report_play_button_state(playback.paused);
            controls.play_button.set_icon_name(if playback.paused {
                "okp-media-playback-start-symbolic"
            } else {
                "okp-media-playback-pause-symbolic"
            });
            controls
                .play_button
                .set_tooltip_text(Some(if playback.paused {
                    "Play (Space)"
                } else {
                    "Pause (Space)"
                }));
            let displayed_speed = {
                let mut state = state.borrow_mut();
                if let (Some(pending), Some(observed)) = (state.pending_speed, playback.speed)
                    && speed_matches(pending, observed)
                {
                    state.pending_speed = None;
                }
                state.pending_speed.or(playback.speed).unwrap_or(1.0)
            };
            controls
                .speed_button
                .set_label(&format_osc_speed(displayed_speed));
            update_fullscreen_button(&controls.fullscreen_button, window.is_fullscreen());
            controls.seek.set_sensitive(has_media && duration > 0.0);

            updating_seek.set(true);
            controls.seek.set_range(0.0, duration.max(1.0));
            controls.seek.set_value(time_pos);
            updating_seek.set(false);

            if load_state == network_media::MediaLoadState::Loading {
                controls.timeline_rail.set_loading(true);
                controls.timeline_rail.pulse();
            } else {
                controls.timeline_rail.set_loading(false);
                let fraction = timeline_buffer::fraction(
                    playback.time_pos,
                    playback.cache_duration,
                    playback.duration,
                );
                controls.timeline_rail.set_buffered_fraction(fraction);
            }

            if let Some(volume) = playback.volume {
                controls.volume.sync_level(volume);
            }

            controls
                .elapsed_label
                .set_text(&time_code::format_clock(time_pos));
            // Unknown duration shows the live `--:--` sentinel only for a network source;
            // local loading remains `-00:00`. The pure core helper owns that distinction
            // and the remaining-time clamp so the shell only projects the value.
            // The seek range still clamps to 0 so the bar stays progress-only /
            // disabled rather than running broken timeline math.
            let is_url = state.borrow().current_url.is_some();
            controls
                .duration_label
                .set_text(&time_code::format_trailing(
                    controls.trailing_time_mode.get(),
                    is_url,
                    time_pos,
                    playback.duration,
                ));
        } else {
            chrome.set_auto_hide_enabled(false);
            controls
                .play_button
                .set_sensitive(has_media || can_pause_page);
            controls.subtitle_button.set_sensitive(has_media);
            controls.audio_button.set_sensitive(has_media);
            controls.speed_button.set_sensitive(has_media);
            sync_transport_buttons(
                &controls.previous_button,
                &controls.next_button,
                transport_steps,
            );
            controls.chapters_button.set_sensitive(has_media);
            controls.screenshot_button.set_sensitive(has_media);
            controls.media_info_button.set_sensitive(has_media);
            controls.fullscreen_button.set_sensitive(has_media);
            controls
                .play_button
                .set_icon_name("okp-media-playback-start-symbolic");
            controls.play_button.set_tooltip_text(Some("Play (Space)"));
            controls.speed_button.set_label("1×");
            update_fullscreen_button(&controls.fullscreen_button, window.is_fullscreen());
            controls.seek.set_sensitive(false);
            updating_seek.set(true);
            controls.seek.set_range(0.0, 1.0);
            controls.seek.set_value(0.0);
            updating_seek.set(false);
            controls.timeline_rail.set_buffered_fraction(0.0);
            controls.timeline_rail.set_loading(false);
            controls.elapsed_label.set_text("00:00");
            controls.duration_label.set_text("-00:00");
        }

        update_media_state_surface(&state, canvas_layers, &media_state_overlay);
        compact_mode.sync_surface_visibility();

        if let (Some(recorder), Some(started_ns)) = (&recorder, started_ns) {
            recorder.record_slow_gtk_section("state-poll", started_ns);
        }

        glib::ControlFlow::Continue
    });
}

/// Caches the active playback item's poster path across 200 ms state polls so
/// steady playback does not re-stat the cache directory or wake the idle poster
/// worker on every tick (#1090).
/// The disk of the media is asked on a thread, as it may never answer; the bar shows
/// what is known (#1663).
struct PlaybackPosterCache {
    key: Option<(u64, u64)>,
    /// The active file's poster and the decoded artwork shown in the docked bar.
    poster: Option<String>,
    texture: Option<gdk::Texture>,
    texture_key: String,
    questions: DiskQuestions<HistoryItem, FoundPoster>,
    /// The number of the last question. An answer to an earlier one shows nothing.
    asked: u64,
}

/// The desktop needs a URI; GTK needs the decoded artwork.
type FoundPoster = Option<(String, Option<gdk::Texture>)>;

impl Default for PlaybackPosterCache {
    fn default() -> Self {
        Self::new(|item| {
            let poster = thumbnails::lookup_cached_poster(item)?;
            let texture = gdk::Texture::from_filename(&poster).ok();
            Some((poster, texture))
        })
    }
}

impl PlaybackPosterCache {
    fn new(find: impl Fn(&HistoryItem) -> FoundPoster + Send + Sync + 'static) -> Self {
        Self {
            key: None,
            poster: None,
            texture: None,
            texture_key: String::new(),
            questions: DiskQuestions::new(find),
            asked: 0,
        }
    }

    /// `lookup` gives the row of what plays, when it has one.
    fn resolve<F>(
        &mut self,
        has_media: bool,
        source_generation: u64,
        posters_finished: u64,
        poster_changed: bool,
        lookup: F,
    ) -> Option<String>
    where
        F: FnOnce() -> Option<HistoryItem>,
    {
        if !has_media {
            self.key = None;
            self.questions.retain(|_| false);
            (self.poster, self.texture) = (None, None);
            return None;
        }
        let next_key = (source_generation, posters_finished);
        if poster_changed || self.key != Some(next_key) {
            // The poster of the same source stays until the answer is there.
            let item = lookup();
            if item.is_none()
                || self
                    .key
                    .is_none_or(|(source, _)| source != source_generation)
            {
                (self.poster, self.texture) = (None, None);
            }
            self.key = Some(next_key);
            self.asked += 1;
            self.questions.retain(|_| false);
            self.questions.ask(item.map(|item| {
                let file = match item.source() {
                    PlaylistItem::Local(path) => Some(path),
                    PlaylistItem::Url(_) => None, // its poster is in the cache
                };
                (self.asked.to_string(), file, item)
            }));
        }
        for (question, found) in self.questions.take() {
            if question == self.asked.to_string() {
                (self.poster, self.texture) =
                    found.map_or((None, None), |(poster, texture)| (Some(poster), texture));
                self.texture_key = format!("playback:{question}");
            }
        }
        self.poster.clone()
    }
}

/// Update `sub-pos` asynchronously when chrome lift or settings change, so an
/// OSC auto-hide transition never blocks the GTK main thread waiting on libmpv's
/// core lock (#1090).
fn sync_playback_subtitle_position(
    mpv: &Mpv,
    subtitle_position_snapshot: &Cell<Option<i64>>,
    subtitle_position: f64,
    recorder: Option<&PresentationRecorder>,
) {
    let position_key = (subtitle_position * 1000.0).round() as i64;
    if subtitle_position_snapshot.replace(Some(position_key)) == Some(position_key) {
        return;
    }
    let subtitle_started_ns = recorder.map(|_| monotonic_ns());
    if let Err(error) = mpv.set_subtitle_position_async(subtitle_position) {
        eprintln!("Failed to position subtitles above playback chrome: {error}");
    }
    if let (Some(recorder), Some(started_ns)) = (recorder, subtitle_started_ns) {
        recorder.record_slow_gtk_section("set-subtitle-position", started_ns);
    }
}

pub(crate) fn sync_native_video_background(
    window: &gtk::ApplicationWindow,
    root_surface: &gtk::Overlay,
    has_media: bool,
) {
    for widget in [
        window.upcast_ref::<gtk::Widget>(),
        root_surface.upcast_ref(),
    ] {
        if has_media {
            widget.add_css_class("has-active-video-plane");
        } else {
            widget.remove_css_class("has-active-video-plane");
        }
    }
}

fn drain_wayland_presentation_feedback(state: &Rc<RefCell<PlayerState>>) {
    let (recorder, dmabuf_feedback, egl_feedback) = {
        let state = state.borrow();
        let dmabuf_feedback = state
            .mpv
            .as_ref()
            .map(Mpv::take_wayland_presentation_feedback)
            .unwrap_or_default();
        let egl_feedback = state
            .native_video_plane
            .as_ref()
            .map(|plane| plane.take_presentation_feedback())
            .unwrap_or_default();
        (
            state.presentation_recorder.clone(),
            dmabuf_feedback,
            egl_feedback,
        )
    };
    if let Some(recorder) = recorder {
        for feedback in dmabuf_feedback {
            recorder.record_wayland_feedback(
                okp_core::presentation_evidence::PresentationBackend::NativeWaylandDmabuf,
                feedback,
            );
        }
        for feedback in egl_feedback {
            recorder.record_wayland_feedback(
                okp_core::presentation_evidence::PresentationBackend::NativeWaylandEgl,
                feedback,
            );
        }
    }
}

pub(crate) fn observe_initial_window_fit(
    state: &Rc<RefCell<PlayerState>>,
    video_dimensions: Option<VideoDimensions>,
) -> bool {
    let Some(video_dimensions) = video_dimensions else {
        return false;
    };
    let mut state = state.borrow_mut();
    state.current_video_dimensions = Some(video_dimensions);
    let source_generation = state.source_generation;
    state.initial_window_fit.observe_dimensions(
        source_generation,
        video_dimensions.width,
        video_dimensions.height,
    )
}

pub(crate) fn take_initial_window_fit(
    state: &Rc<RefCell<PlayerState>>,
) -> Option<window_fit::InitialFitRequest> {
    let mut state = state.borrow_mut();
    let source_generation = state.source_generation;
    state.initial_window_fit.take(source_generation)
}

/// The first fit of the source that is open, once the window is on a monitor and no browse page
/// covers the source. Until then it stays pending; a fullscreen or maximized window uses it up without a resize.
pub(crate) fn take_window_fit_when_placed(
    window: &gtk::ApplicationWindow,
    window_bounds: &RefCell<Option<PlayerWindowBounds>>,
    state: &Rc<RefCell<PlayerState>>,
    covered: bool,
) -> Option<window_fit::InitialFitRequest> {
    let placed = window.is_fullscreen()
        || window.is_maximized()
        || player_window_fit_area_available(window, window_bounds);
    (window.is_mapped() && placed && !covered)
        .then(|| take_initial_window_fit(state))
        .flatten()
}

fn run_presentation_exercise(state: &Rc<RefCell<PlayerState>>, playback: Option<PlaybackState>) {
    use okp_core::presentation_evidence::PresentationAction;

    let playing = playback.is_some_and(|playback| !playback.paused && playback.time_pos.is_some());
    let action = {
        let mut state = state.borrow_mut();
        state
            .presentation_exercise
            .as_mut()
            .and_then(|exercise| exercise.poll(monotonic_ns(), playing))
    };
    let Some(action) = action else {
        return;
    };
    let state = state.borrow();
    let Some(mpv) = state.mpv.as_ref() else {
        return;
    };
    let result = match action {
        PresentationAction::SeekForward | PresentationAction::SeekBackward => {
            mpv.seek_relative(action.seek_seconds().unwrap_or_default())
        }
        PresentationAction::SpeedDouble | PresentationAction::SpeedNormal => {
            mpv.set_speed(action.speed().unwrap_or(1.0))
        }
    };
    if let Err(error) = result {
        eprintln!("Presentation exercise action {action:?} failed: {error}");
        return;
    }
    if let Some(recorder) = state.presentation_recorder.as_ref() {
        recorder.record_action(action);
    }
}

/// Leave the browse pages when something new was opened since the last poll. A file from the
/// file manager, a drop, or Open URL used to start behind Home while another film was loaded.
/// An album keeps its own pages: the poll puts them back while the Music lane plays.
pub(crate) fn bring_player_forward(
    state: &Rc<RefCell<PlayerState>>,
    surface: &EmptySurface,
    shown_open_serial: &Cell<u64>,
) {
    let serial = state.borrow().player_open_serial;
    if shown_open_serial.replace(serial) != serial {
        surface.close_browse();
    }
}

/// The playback state this poll shows. Notes on the way whether it waits for the network.
fn poll_presented_playback(
    state: &Rc<RefCell<PlayerState>>,
    playback: Option<PlaybackState>,
) -> Option<PlaybackState> {
    let mut state = state.borrow_mut();
    let playback = presented_playback(&state, playback);
    let engine = state
        .mpv
        .as_ref()
        .map(Mpv::observed_playback_diagnostics)
        .unwrap_or_default();
    follow_network_wait(&mut state, playback, &engine, Instant::now());
    playback
}

/// Follow whether playback waits for the network, once a poll, for the cue over the canvas.
fn follow_network_wait(
    state: &mut PlayerState,
    playback: Option<PlaybackState>,
    engine: &PlaybackDiagnostics,
    now: Instant,
) {
    let facts = NetworkWaitFacts {
        opening: state.media_load_state == network_media::MediaLoadState::Loading,
        playing: state.media_load_state == network_media::MediaLoadState::Playing
            && playback.is_some_and(|playback| !playback.paused),
        // A video from the replay cache keeps its address but plays from disk.
        remote: state.current_url.is_some() && state.replay_engine_path.is_none(),
        refilling: engine.paused_for_cache,
        stalled: engine.seeking || engine.core_idle,
    };
    let refilled = engine
        .cache_buffering_state
        .filter(|_| engine.paused_for_cache);
    state.buffering_line = state
        .network_wait
        .observe(facts, now)
        .then(|| buffering_label(refilled));
}

fn cover_waits_with_thumbnail(state: &PlayerState) -> bool {
    let cover = state.picture_cover.as_ref();
    cover.is_some_and(picture_cover::PictureCover::waits_with_thumbnail)
}

/// The engine has loaded a page before its first picture is there. While its thumbnail stands in
/// for that, the page still loads for the viewer.
fn shown_load_state(state: &PlayerState) -> network_media::MediaLoadState {
    use network_media::MediaLoadState;
    match state.media_load_state {
        MediaLoadState::Playing if cover_waits_with_thumbnail(state) => MediaLoadState::Loading,
        other => other,
    }
}

/// The layers over the canvas for the surface that owns the window right now.
pub(crate) fn current_canvas_layers(
    state: &Rc<RefCell<PlayerState>>,
    surface: &EmptySurface,
    compact: bool,
    has_media: bool,
    playback: Option<PlaybackState>,
) -> CanvasLayers {
    canvas_layers::project(CanvasInputs {
        owner: surface.canvas_owner(compact),
        has_media,
        song: current_audio_path(state).is_some(),
        load_state: shown_load_state(&state.borrow()),
        paused: playback.is_some_and(|playback| playback.paused),
        buffering: state.borrow().buffering_line.is_some(),
    })
}

/// Show the paused, loading, buffering, or recovery cue over the canvas. Raw engine detail stays
/// behind the error card's explicit Copy details action.
fn update_media_state_surface(
    state: &Rc<RefCell<PlayerState>>,
    layers: CanvasLayers,
    overlay: &MediaStateOverlay,
) {
    let (can_retry, loading_text, failure, details, waits) = {
        let state = state.borrow();
        let details = (state.media_load_state == network_media::MediaLoadState::Failed)
            .then(|| super::failure_details(&state));
        overlay
            .over_thumbnail
            .set(cover_waits_with_thumbnail(&state));
        let loading_text = (shown_load_state(&state) == network_media::MediaLoadState::Loading
            && state.current_url.is_some())
        .then(|| state.url_resolver.open_progress_label())
        .flatten()
        .or_else(|| state.buffering_line.clone());
        (
            state.retry_load_source.is_some(),
            loading_text,
            state.last_load_diagnostic.clone(),
            details,
            crate::queue_resume::page_waits(&state),
        )
    };
    overlay.update(
        layers,
        can_retry,
        loading_text.as_deref(),
        failure.as_ref(),
        details.as_deref(),
        waits,
    );
}

/// Under `OKP_DEBUG_INTERACTIONS`, report each change of the play/pause state the
/// canonical controls show, as read back from libmpv. Display-backed smokes use
/// it to prove a click really paused or resumed playback without sampling
/// pixels (#1182).
fn report_play_button_state(paused: bool) {
    thread_local! {
        static SHOWN_PAUSED: Cell<Option<bool>> = const { Cell::new(None) };
    }
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_none() {
        return;
    }
    if SHOWN_PAUSED.with(|shown| shown.replace(Some(paused))) != Some(paused) {
        eprintln!(
            "interaction: play-button paused={paused} t_ns={}",
            monotonic_ns()
        );
    }
}

pub(crate) fn video_click_source(state: &PlayerState) -> Option<u64> {
    has_loaded_media_state(state).then_some(state.source_generation)
}

pub(crate) fn connect_video_clicks(
    video_area: &gtk::Widget,
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    suppress_video_click: Rc<Cell<bool>>,
) {
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    let reset_suppression = Rc::clone(&suppress_video_click);
    // Play of what waits gives up a film that is still looked for (see `play_or_pause`), but a click
    // can be the first of two, which ask for the full screen and choose nothing. This is the choice
    // that such a click would give up, until GTK says that no second one follows.
    let gives_up = Rc::new(Cell::new(None::<Choice>));
    // Whether GTK has said so of the press that is not released yet.
    let is_single = Rc::new(Cell::new(false));
    {
        let (gives_up, is_single) = (Rc::clone(&gives_up), Rc::clone(&is_single));
        click.connect_pressed(move |_, press_count, _, _| {
            reset_suppression.set(false);
            is_single.set(false);
            if press_count > 1 {
                gives_up.set(None);
            }
        });
    }
    {
        let (gives_up, is_single) = (Rc::clone(&gives_up), Rc::clone(&is_single));
        let state = Rc::clone(&state);
        click.connect_stopped(move |_| {
            is_single.set(true);
            give_up_the_choice(&state, gives_up.take());
        });
    }

    let click_window = window.clone();
    let click_state = Rc::clone(&state);
    // A single click toggles play/pause at once; the second click of a
    // double-click undoes it before toggling fullscreen (#1182).
    let arbiter = Cell::new(video_click::ClickArbiter::new());
    // Whether the first click has ended a pause that was the player's own, and whether what it
    // played had waited for Play. The window can have told History of the play between the two.
    let was_held = Cell::new(false);
    let had_waited = Cell::new(false);
    click.connect_released(move |_, press_count, _, _| {
        let debug = env::var_os("OKP_DEBUG_INTERACTIONS").is_some();
        if suppress_video_click.replace(false) {
            let mut cancelled = arbiter.get();
            cancelled.cancel();
            arbiter.set(cancelled);
            if debug {
                eprintln!("interaction: video-click-suppressed-by-window-drag");
            }
            return;
        }
        // CLOCK_MONOTONIC stamps let a smoke split input delivery from the
        // player's own release-to-commit time.
        let released_ns = monotonic_ns();
        if debug && press_count == 1 {
            eprintln!("interaction: video-single-click-released t_ns={released_ns}");
        }
        let mut next = arbiter.get();
        let action = next.release(press_count, video_click_source(&click_state.borrow()));
        arbiter.set(next);
        match action {
            video_click::ClickAction::Ignore => {}
            video_click::ClickAction::TogglePlayPause => {
                was_held.set(click_state.borrow().history.is_held());
                had_waited.set(click_state.borrow().history.awaiting_play());
                let starts = crate::playback::would_start_what_waits(&click_state);
                if !crate::playback::click_on_the_picture(&click_state) {
                    arbiter.set(video_click::ClickArbiter::new());
                    return;
                }
                gives_up.set(starts.then(|| click_state.borrow().last_choice.last()));
                if is_single.get() {
                    give_up_the_choice(&click_state, gives_up.take());
                }
                if debug {
                    eprintln!(
                        "interaction: video-single-click-committed t_ns={} released_t_ns={released_ns}",
                        monotonic_ns()
                    );
                }
            }
            video_click::ClickAction::ToggleFullscreen
            | video_click::ClickAction::UndoPlayPauseAndToggleFullscreen => {
                if action == video_click::ClickAction::UndoPlayPauseAndToggleFullscreen {
                    // The arbiter already consumed the first click. Never retry a
                    // toggle or block fullscreen if the undo cannot be submitted.
                    // The viewer wanted the full screen, and has paused nothing.
                    let sent = crate::playback::take_play_back(
                        &click_state,
                        had_waited.get(),
                        was_held.get(),
                    );
                    if debug {
                        if sent {
                            eprintln!("interaction: video-double-click-undo-play-pause");
                        } else {
                            eprintln!("interaction: video-double-click-undo-failed");
                        }
                    }
                }
                if restore_compact_mode(&click_window) {
                    if debug {
                        eprintln!("interaction: video-double-click-compact-restore");
                    }
                } else {
                    if debug {
                        eprintln!("interaction: video-double-click-fullscreen");
                    }
                    toggle_fullscreen(&click_window, &click_state);
                }
            }
        }
    });

    video_area.add_controller(click);
}

/// The viewer has played what waits: `choice`, the last one then, does not open over it when it is
/// still on its way. What was chosen since is the later choice.
fn give_up_the_choice(state: &Rc<RefCell<PlayerState>>, choice: Option<Choice>) {
    if choice.is_some_and(|choice| crate::playlist_ops::is_last_choice(state, choice)) {
        crate::playlist_ops::choose(state);
    }
}

pub(crate) fn connect_player_context_menu(
    player_root: &gtk::Overlay,
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    chrome: Rc<ChromeVisibility>,
    reach: PlayerCommandReach,
) {
    let context_click = gtk::GestureClick::new();
    context_click.set_button(gdk::BUTTON_SECONDARY);
    context_click.set_propagation_phase(gtk::PropagationPhase::Bubble);

    let context_root = player_root.clone();
    let context_window = window.clone();
    let context_state = Rc::clone(&state);
    let context_toast = Rc::clone(&status_toast);
    let context_chrome = Rc::clone(&chrome);
    let context_reach = reach.clone();
    context_click.connect_pressed(move |gesture, _, x, y| {
        let Some(target) = context_root.pick(x, y, gtk::PickFlags::INSENSITIVE) else {
            return;
        };
        if player_context_menu_target_is_interactive(&context_root, &target) {
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!("interaction: player-context-menu-suppressed");
            }
            return;
        }

        gesture.set_state(gtk::EventSequenceState::Claimed);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: player-context-menu-open x={x:.0} y={y:.0}");
        }
        show_player_context_menu(
            &context_root,
            &context_window,
            Rc::clone(&context_state),
            Rc::clone(&context_toast),
            Rc::clone(&context_chrome),
            &context_reach,
            (x, y),
        );
    });

    player_root.add_controller(context_click);
}

/// Restore #281's whole-surface behavior: a left-drag that clears the movement
/// threshold anywhere on a non-interactive, non-OSC surface (video, letterbox,
/// empty background, idle canvas) begins a compositor-native window move.
/// A click that stays under the threshold falls through to the play/pause and
/// double-click-fullscreen gestures untouched, and interactive surfaces keep
/// their own input.
pub(crate) fn connect_player_window_move(
    player_root: &gtk::Overlay,
    window: &gtk::ApplicationWindow,
) -> Rc<Cell<bool>> {
    let suppress_video_click = Rc::new(Cell::new(false));
    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    drag.set_propagation_phase(gtk::PropagationPhase::Bubble);

    let move_root = player_root.clone();
    let move_window = window.clone();
    let already_moving = Rc::new(Cell::new(false));
    let drag_sequence = Rc::new(Cell::new(0_u64));
    let begin_moving = Rc::clone(&already_moving);
    let begin_sequence = Rc::clone(&drag_sequence);
    let blocked = Rc::new(Cell::new(true));
    let begin_blocked = Rc::clone(&blocked);
    drag.connect_drag_begin(move |_, x, y| {
        // The title bar can hide before the first movement event. Capture
        // ownership at the press, while the original target is still present.
        let blocked = move_root
            .pick(x, y, gtk::PickFlags::INSENSITIVE)
            .map(|target| overlay_drag_blocked(&move_root, &target))
            .unwrap_or(true);
        begin_blocked.set(blocked);
        // Some compositors consume the release while owning the native move.
        // A new GTK sequence is therefore also a recovery boundary for stale
        // shell state, independent of whether end/cancel was delivered.
        let recovered_stale_move = begin_moving.replace(false);
        let sequence = begin_sequence.get().saturating_add(1);
        begin_sequence.set(sequence);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!(
                "interaction: player-window-move-begin sequence={sequence} recovered-stale={recovered_stale_move}"
            );
        }
    });
    let update_moving = Rc::clone(&already_moving);
    let update_suppression = Rc::clone(&suppress_video_click);
    let update_sequence = Rc::clone(&drag_sequence);
    drag.connect_drag_update(move |gesture, offset_x, offset_y| {
        // Compact mode owns its own drag-to-move (and snap) gesture; leave it be
        // so a single drag never begins two moves.
        if window_compact_mode_active(&move_window) {
            return;
        }

        let context = video_click::WindowDragContext {
            fullscreen: move_window.is_fullscreen(),
            maximized: move_window.is_maximized(),
            over_interactive: blocked.get(),
            already_moving: update_moving.get(),
        };
        match video_click::window_drag_action(context, offset_x, offset_y) {
            video_click::WindowDragAction::Hold => {}
            video_click::WindowDragAction::BeginMove => {
                update_moving.set(true);
                update_suppression.set(true);
                if !begin_native_window_move_from_drag(gesture, &move_window) {
                    update_moving.set(false);
                    update_suppression.set(false);
                    return;
                }
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!(
                        "interaction: player-window-move sequence={}",
                        update_sequence.get()
                    );
                }
            }
        }
    });
    let end_moving = Rc::clone(&already_moving);
    let end_sequence = Rc::clone(&drag_sequence);
    drag.connect_drag_end(move |_, _, _| {
        end_moving.set(false);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!(
                "interaction: player-window-move-end sequence={}",
                end_sequence.get()
            );
        }
    });
    let cancel_moving = Rc::clone(&already_moving);
    let cancel_sequence = Rc::clone(&drag_sequence);
    drag.connect_cancel(move |_, _| {
        cancel_moving.set(false);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!(
                "interaction: player-window-move-cancel sequence={}",
                cancel_sequence.get()
            );
        }
    });

    player_root.add_controller(drag);
    suppress_video_click
}

fn overlay_drag_blocked(root: &gtk::Overlay, target: &gtk::Widget) -> bool {
    // A title strip handles its own thresholded drag. Its events bubble to the
    // overlay, but a second native move would reuse the same Wayland seat serial.
    std::iter::successors(Some(target.clone()), gtk::Widget::parent)
        .take_while(|widget| widget != root)
        .any(|widget| widget.has_css_class("okp-native-drag-owner"))
        || player_context_menu_target_is_interactive(root, target)
}

pub(crate) fn player_context_menu_target_is_interactive(
    player_root: &gtk::Overlay,
    target: &gtk::Widget,
) -> bool {
    const BLOCKING_CSS_CLASSES: [&str; 5] = [
        "okp-time-label",
        "okp-timeline",
        "okp-volume-control",
        "okp-up-next-panel",
        "okp-resize-handle",
    ];

    let mut current = Some(target.clone());
    while let Some(widget) = current {
        if widget == *player_root {
            return false;
        }
        if widget.is::<gtk::Button>()
            || widget.is::<gtk::MenuButton>()
            || widget.is::<gtk::ToggleButton>()
            || widget.is::<gtk::CheckButton>()
            || widget.is::<gtk::Scale>()
            || widget.is::<gtk::Scrollbar>()
            || widget.is::<gtk::ScrolledWindow>()
            || widget.is::<gtk::Paned>()
            || widget.is::<gtk::Entry>()
            || widget.is::<gtk::SearchEntry>()
            || widget.is::<gtk::PasswordEntry>()
            || widget.is::<gtk::Text>()
            || widget.is::<gtk::TextView>()
            || widget.is::<gtk::SpinButton>()
            || widget.is::<gtk::DropDown>()
            || widget.is::<gtk::Switch>()
            || widget.is::<gtk::ListBoxRow>()
            || widget.is::<gtk::Popover>()
            || BLOCKING_CSS_CLASSES
                .iter()
                .any(|class| widget.has_css_class(class))
        {
            return true;
        }
        current = widget.parent();
    }
    false
}

pub(crate) fn show_player_context_menu(
    player_root: &gtk::Overlay,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    chrome: Rc<ChromeVisibility>,
    reach: &PlayerCommandReach,
    point: (f64, f64),
) {
    let (x, y) = point;
    let popover = gtk::Popover::new();
    prepare_track_popover(&popover, PlayerPopoverKind::AdvancedCommands);
    popover.set_position(if x < f64::from(parent.width()) / 2.0 {
        gtk::PositionType::Right
    } else {
        gtk::PositionType::Left
    });
    connect_popover_chrome_pin(&popover, chrome);
    popover.set_parent(player_root);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(
        x.round() as i32,
        y.round() as i32,
        1,
        1,
    )));
    populate_command_popover(
        &popover,
        parent,
        state,
        status_toast,
        reach,
        PlayerCommandSurface::ContextMenu,
    );
    popover.connect_closed(|popover| popover.unparent());
    popover.popup();
}

#[cfg(test)]
mod window_drag_tests {
    use super::*;

    /// The window manager can take the pointer in a drag, and the release then never comes. The next
    /// press is a click of its own.
    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_release_of_a_drag_is_no_click_and_the_next_press_is_one_again() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder().build();
            let picture = gtk::DrawingArea::new();
            window.set_child(Some(&picture));
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let dragged = Rc::new(Cell::new(false));
            connect_video_clicks(
                picture.upcast_ref(),
                &window,
                Rc::clone(&state),
                Rc::clone(&dragged),
            );
            let click = picture
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(Result::ok)
                .find_map(|controller| controller.downcast::<gtk::GestureClick>().ok())
                .expect("the picture takes clicks");
            let is_full = || state.borrow().fullscreen_toggle.generation() > 0;
            let before = state.borrow().fullscreen_toggle.generation();
            assert_eq!(before, 0);

            // A second release asks for the full screen, unless it ends a drag.
            click.emit_by_name::<()>("pressed", &[&2, &0.0, &0.0]);
            dragged.set(true);
            click.emit_by_name::<()>("released", &[&2, &0.0, &0.0]);
            assert!(!is_full(), "the release of a drag was taken for a click");
            assert!(!dragged.get(), "it is used up");

            dragged.set(true); // this drag has no release
            click.emit_by_name::<()>("pressed", &[&2, &0.0, &0.0]);
            assert!(!dragged.get(), "the next press begins anew");
            click.emit_by_name::<()>("released", &[&2, &0.0, &0.0]);
            assert!(is_full(), "a click after a drag does nothing");
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_title_bar_and_canvas_never_both_own_one_drag() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder().build();
            let root = gtk::Overlay::new();
            let canvas = gtk::DrawingArea::new();
            root.set_child(Some(&canvas));
            let chrome = build_player_window_chrome(&window, Rc::new(StatusToast::new()));
            let title = gtk::Label::new(Some("Title"));
            chrome.drag_zone.append(&title);
            root.add_overlay(chrome.widget());
            window.set_child(Some(&root));

            assert!(!overlay_drag_blocked(&root, canvas.upcast_ref()));
            assert!(overlay_drag_blocked(
                &root,
                chrome.browse_button.upcast_ref()
            ));
            // A non-interactive label keeps the context menu and delegates
            // movement to the title strip, never to both drag gestures.
            assert!(!player_context_menu_target_is_interactive(
                &root,
                title.upcast_ref()
            ));
            assert!(overlay_drag_blocked(&root, title.upcast_ref()));
            assert!(overlay_drag_blocked(&root, chrome.drag_zone.upcast_ref()));
            window.close();
        });
    }
}

#[cfg(test)]
mod gtk_gl_tests {
    use super::*;

    const LLVMPIPE: Option<&str> = Some("llvmpipe (LLVM 20.1.2)");

    /// The retry-ladder tests below fake engine creation, so they also accept
    /// every mpv.conf line up front instead of asking the host's libmpv.
    fn mpv_creation_plan(
        state: &Rc<RefCell<PlayerState>>,
        gtk_renderer: Option<&str>,
    ) -> MpvCreationPlan {
        mpv_creation_plan_with(state, gtk_renderer, |_| Ok(()))
    }

    /// Stands in for libmpv: refuses the named options, accepts the rest.
    fn libmpv_refusing(
        names: &'static [&'static str],
    ) -> impl FnMut(&okp_core::raw_mpv_config::RawMpvOption) -> Result<(), String> {
        move |option| {
            if names.contains(&option.name.as_str()) {
                Err(format!("libmpv rejected {} (invalid value).", option.name))
            } else {
                Ok(())
            }
        }
    }

    type MpvOptions = Vec<(String, String)>;

    /// Engine creation that fails, like `Mpv::apply_options`, when any option
    /// it is handed is one libmpv refuses.
    fn engine_refusing(
        names: &'static [&'static str],
    ) -> impl Fn(&str, &[(String, String)]) -> Result<MpvOptions, String> {
        move |_hwdec, options| match options
            .iter()
            .find(|(name, _)| names.contains(&name.as_str()))
        {
            Some((name, _)) => Err(format!("libmpv rejected {name}")),
            None => Ok(options.to_vec()),
        }
    }

    fn started_options(
        root: &tempfile::TempDir,
        mpv_conf: &str,
        refused: &'static [&'static str],
    ) -> (MpvOptions, PlayerState) {
        let mut player = test_player(root);
        player.settings.set_hardware_decode_enabled(false);
        player.settings.set_raw_mpv_config(mpv_conf);
        let state = Rc::new(RefCell::new(player));
        let plan = mpv_creation_plan_with(&state, None, libmpv_refusing(refused));
        let (options, _) =
            create_regular_mpv_with(&plan, engine_refusing(refused)).expect("an engine starts");
        let player = Rc::try_unwrap(state).ok().unwrap().into_inner();
        (options, player)
    }

    #[test]
    fn a_settings_file_that_cannot_be_used_is_told_once() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(&path, "{ half").unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(path),
            ..PlayerState::default()
        }));
        assert!(take_startup_notice(&state).unwrap().contains("damaged"));
        assert_eq!(take_startup_notice(&state), None);
    }

    #[test]
    fn mpv_conf_all_valid_block_starts_with_every_option_and_no_notice() {
        let root = tempfile::tempdir().unwrap();
        let (options, player) = started_options(
            &root,
            "log-file=/var/log/okp-mpv.log\nmsg-level=all=v",
            &["vf"],
        );
        assert_eq!(
            options,
            [
                ("log-file".into(), "/var/log/okp-mpv.log".into()),
                ("msg-level".into(), "all=v".into()),
            ]
        );
        assert_eq!(player.pending_mpv_conf_notice, None);
        assert_eq!(player.mpv_conf_startup_problem, None);
    }

    #[test]
    fn mpv_conf_mixed_block_keeps_valid_options_and_reports_the_refused_one() {
        let root = tempfile::tempdir().unwrap();
        let (options, mut player) = started_options(
            &root,
            "log-file=/var/log/okp-mpv.log\nmsg-level=all=v\nvf=format=colormatrix=bt601",
            &["vf"],
        );
        assert_eq!(
            options,
            [
                ("log-file".into(), "/var/log/okp-mpv.log".into()),
                ("msg-level".into(), "all=v".into()),
            ],
            "the unrelated log-file must survive the refused vf line"
        );
        let problem = player.mpv_conf_startup_problem.clone().expect("reported");
        assert!(problem.contains("Line 3: libmpv rejected vf"), "{problem}");
        let state = Rc::new(RefCell::new(std::mem::take(&mut player)));
        assert_eq!(
            take_mpv_conf_notice(&state).as_deref(),
            Some("mpv.conf: skipped line 3; other options applied")
        );
        assert_eq!(take_mpv_conf_notice(&state), None, "the toast shows once");
    }

    #[test]
    fn mpv_conf_all_invalid_block_starts_bare_and_says_nothing_applied() {
        let root = tempfile::tempdir().unwrap();
        let (options, player) =
            started_options(&root, "vf=format=colormatrix=bt601\nvo=gpu", &["vf"]);
        assert!(options.is_empty());
        assert_eq!(
            player.pending_mpv_conf_notice.as_deref(),
            Some("mpv.conf: no option could be applied")
        );
        assert!(
            player
                .mpv_conf_startup_problem
                .unwrap()
                .contains("Line 2: vo is managed by OK Player.")
        );
    }

    fn test_player(root: &tempfile::TempDir) -> PlayerState {
        PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            ..PlayerState::default()
        }
    }

    #[test]
    fn mpv_creation_uses_software_defaults_only_for_the_current_renderer() {
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(test_player(&root)));
        assert_eq!(
            mpv_creation_plan(&state, LLVMPIPE).raw_options,
            [
                ("opengl-pbo".into(), "no".into()),
                ("fbo-format".into(), "rgba8".into()),
                ("gpu-dumb-mode".into(), "yes".into()),
            ]
        );

        state
            .borrow_mut()
            .settings
            .set_raw_mpv_config("opengl-pbo=yes\ncache=yes");
        assert_eq!(
            mpv_creation_plan(&state, LLVMPIPE).raw_options,
            [
                ("fbo-format".into(), "rgba8".into()),
                ("gpu-dumb-mode".into(), "yes".into()),
                ("opengl-pbo".into(), "yes".into()),
                ("cache".into(), "yes".into()),
            ]
        );
        for renderer in [Some("Mesa Intel(R) UHD Graphics 620"), None] {
            assert_eq!(
                mpv_creation_plan(&state, renderer).raw_options,
                [
                    ("opengl-pbo".into(), "yes".into()),
                    ("cache".into(), "yes".into()),
                ]
            );
        }
    }

    #[test]
    fn non_gtk_startup_after_llvmpipe_does_not_inherit_gl_options() {
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(test_player(&root)));
        state
            .borrow_mut()
            .settings
            .set_raw_mpv_config("opengl-pbo=yes\ncache=yes");

        let gtk = mpv_creation_plan(&state, LLVMPIPE);
        assert_eq!(gtk.fallback_options.len(), 3);
        let non_gtk = mpv_creation_plan(&state, None);
        assert_eq!(
            non_gtk.raw_options,
            [
                ("opengl-pbo".into(), "yes".into()),
                ("cache".into(), "yes".into()),
            ]
        );
        assert!(non_gtk.fallback_options.is_empty());
    }

    #[test]
    fn software_gl_retries_drop_user_options_before_renderer_defaults() {
        let root = tempfile::tempdir().unwrap();
        let mut player = test_player(&root);
        player.settings.set_hardware_decode_enabled(true);
        player
            .settings
            .set_raw_mpv_config("hwdec=invalid\nopengl-pbo=yes");
        let plan = mpv_creation_plan(&Rc::new(RefCell::new(player)), LLVMPIPE);
        let mut calls = Vec::new();
        let result = create_regular_mpv_with(&plan, |hwdec, options| {
            calls.push((hwdec.to_owned(), options.to_vec()));
            match hwdec {
                "invalid" => Err("bad user option"),
                "no" => Ok(()),
                _ => Err("unavailable decoder"),
            }
        });
        assert_eq!(
            result,
            Some(((), hwdec_policy::HwdecSource::RendererForced))
        );
        let defaults = vec![
            ("opengl-pbo".into(), "no".into()),
            ("fbo-format".into(), "rgba8".into()),
            ("gpu-dumb-mode".into(), "yes".into()),
        ];
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, "invalid");
        assert_eq!(calls[1].0, hwdec_policy::LINUX_ZERO_COPY_HWDEC);
        assert_eq!(calls[1].1, defaults);
        assert_eq!(calls[2], ("no".into(), defaults));
    }

    #[test]
    fn unsupported_gl_options_still_allow_a_bare_cpu_start() {
        let root = tempfile::tempdir().unwrap();
        let mut player = test_player(&root);
        player.settings.set_hardware_decode_enabled(false);
        let plan = mpv_creation_plan(&Rc::new(RefCell::new(player)), LLVMPIPE);
        let mut calls = Vec::new();
        let result = create_regular_mpv_with(&plan, |hwdec, options| {
            calls.push((hwdec.to_owned(), options.len()));
            options.is_empty().then_some(()).ok_or("unsupported option")
        });
        assert_eq!(calls, [("no".into(), 3), ("no".into(), 0)]);
        assert_eq!(result, Some(((), hwdec_policy::HwdecSource::UserDisabled)));
    }

    fn rejects_options_containing(
        key: &str,
    ) -> impl Fn(&str, &[(String, String)]) -> Result<(), &'static str> {
        let key = key.to_owned();
        move |_hwdec, options| {
            if options.iter().any(|(name, _)| name == &key) {
                Err("rejected option")
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn rejected_injected_gl_default_preserves_valid_user_mpv_conf_options() {
        let root = tempfile::tempdir().unwrap();
        let mut player = test_player(&root);
        player.settings.set_hardware_decode_enabled(false);
        player.settings.set_raw_mpv_config("cache=yes");
        let plan = mpv_creation_plan(&Rc::new(RefCell::new(player)), LLVMPIPE);
        let mut calls = Vec::new();
        let create = rejects_options_containing("gpu-dumb-mode");
        let result = create_regular_mpv_with(&plan, |hwdec, options| {
            calls.push((hwdec.to_owned(), options.to_vec()));
            create(hwdec, options)
        });
        assert_eq!(result, Some(((), hwdec_policy::HwdecSource::UserDisabled)));
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, hwdec_policy::HWDEC_OFF);
        assert!(calls[0].1.iter().any(|(name, _)| name == "gpu-dumb-mode"));
        assert!(calls[0].1.iter().any(|(name, _)| name == "cache"));
        assert_eq!(
            calls[1],
            (hwdec_policy::HWDEC_OFF.into(), plan.fallback_options)
        );
        assert_eq!(
            calls[2],
            (
                hwdec_policy::HWDEC_OFF.into(),
                vec![("cache".into(), "yes".into())]
            )
        );
    }

    #[test]
    fn invalid_user_mpv_conf_still_tries_injected_gl_defaults_before_bare_fallback() {
        let root = tempfile::tempdir().unwrap();
        let mut player = test_player(&root);
        player.settings.set_hardware_decode_enabled(false);
        player.settings.set_raw_mpv_config("cache=not-a-bool");
        let plan = mpv_creation_plan(&Rc::new(RefCell::new(player)), LLVMPIPE);
        let mut calls = Vec::new();
        let create = rejects_options_containing("gpu-dumb-mode");
        let result = create_regular_mpv_with(&plan, |hwdec, options| {
            calls.push((hwdec.to_owned(), options.len()));
            if options.iter().any(|(name, _)| name == "cache") {
                Err("invalid user option")
            } else {
                create(hwdec, options)
            }
        });
        assert_eq!(result, Some(((), hwdec_policy::HwdecSource::UserDisabled)));
        assert_eq!(
            calls,
            [
                (hwdec_policy::HWDEC_OFF.into(), 4),
                (hwdec_policy::HWDEC_OFF.into(), 3),
                (hwdec_policy::HWDEC_OFF.into(), 1),
                (hwdec_policy::HWDEC_OFF.into(), 0),
            ]
        );
    }

    #[test]
    fn rejected_injected_and_user_options_fall_back_to_bare_cpu_start() {
        let root = tempfile::tempdir().unwrap();
        let mut player = test_player(&root);
        player.settings.set_hardware_decode_enabled(false);
        player.settings.set_raw_mpv_config("cache=yes");
        let plan = mpv_creation_plan(&Rc::new(RefCell::new(player)), LLVMPIPE);
        let mut calls = Vec::new();
        let result = create_regular_mpv_with(&plan, |hwdec, options| {
            calls.push((hwdec.to_owned(), options.len()));
            options.is_empty().then_some(()).ok_or("rejected option")
        });
        assert_eq!(result, Some(((), hwdec_policy::HwdecSource::UserDisabled)));
        assert_eq!(
            calls,
            [
                (hwdec_policy::HWDEC_OFF.into(), 4),
                (hwdec_policy::HWDEC_OFF.into(), 3),
                (hwdec_policy::HWDEC_OFF.into(), 1),
                (hwdec_policy::HWDEC_OFF.into(), 0),
            ]
        );
    }

    #[test]
    fn resize_requests_a_fresh_frame_only_on_software_gl() {
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(test_player(&root)));
        let mut requests = Vec::new();
        for (renderer, width) in [(LLVMPIPE, 800), (Some("AMD Radeon"), 1024)] {
            let plan = mpv_creation_plan(&state, renderer);
            resize_gtk_gl_area(&state, width, 600, plan.gtk_software_gl, || {
                requests.push(state.borrow().render_target_size.unwrap().width);
            });
            assert_eq!(state.borrow().render_target_size.unwrap().width, width);
        }
        assert_eq!(requests, [800]);
    }
}

#[cfg(test)]
mod native_render_notifier_tests {
    use super::*;

    #[test]
    fn screenshot_render_upgrades_a_coalesced_update() {
        let notifier = NativeRenderNotifier::new();

        notifier.notify();
        notifier.force_render();

        assert_eq!(
            notifier.wait(),
            Some(NativeRenderRequest {
                pending: true,
                force: true,
            })
        );
    }
}

#[cfg(test)]
mod native_engine_start_tests {
    use super::*;

    #[test]
    fn a_realized_but_unallocated_host_cannot_carry_an_engine() {
        // The regression this guards: the engine was built on `realize`, where
        // GTK has not allocated the host yet, so mpv fixed a 1x1 placeholder as
        // its Wayland embed size and configured its first frames against it.
        assert!(!native_engine_host_is_ready(true, 0, 0));
        assert!(!native_engine_host_is_ready(true, 1920, 0));
        assert!(!native_engine_host_is_ready(true, 0, 1080));
    }

    #[test]
    fn an_allocated_but_unrealized_host_cannot_carry_an_engine() {
        // Allocation can precede realization; the plane needs the wl_surface
        // that only realization provides, so this edge must not start it either.
        assert!(!native_engine_host_is_ready(false, 1920, 1080));
    }

    #[test]
    fn a_realized_and_allocated_host_carries_an_engine() {
        assert!(native_engine_host_is_ready(true, 1920, 1080));
        assert!(native_engine_host_is_ready(true, 1, 1));
    }

    #[test]
    fn a_negative_allocation_is_not_a_size() {
        assert!(!native_engine_host_is_ready(true, -1, 1080));
        assert!(!native_engine_host_is_ready(true, 1920, -1));
    }

    #[test]
    fn the_native_start_latch_fires_once_whichever_edge_completes_the_pair() {
        // Realize first: the 0x0 placeholder must not start the engine, the first
        // real allocation does, and later resizes do not start a second one.
        let latch = NativeStartLatch::default();
        assert!(!latch.claim(true, 0, 0));
        assert!(latch.claim(true, 1920, 1080));
        assert!(!latch.claim(true, 1280, 720));

        // Allocation first: nothing until the widget is realized, then exactly once.
        let latch = NativeStartLatch::default();
        assert!(!latch.claim(false, 1920, 1080));
        assert!(latch.claim(true, 1920, 1080));
        assert!(!latch.claim(true, 1920, 1080));

        // Unrealize resets it, so the next realization builds a new engine.
        latch.reset();
        assert!(!latch.claim(false, 1920, 1080));
        assert!(latch.claim(true, 1920, 1080));
    }

    #[test]
    fn render_device_probe_requires_a_render_node() {
        let dir = tempfile::tempdir().expect("temp dri dir");
        assert!(!accessible_dri_render_device_exists(dir.path()));

        // A display-only card node is not enough for VA-API Wayland render probing.
        fs::write(dir.path().join("card0"), b"card").expect("write card0");
        assert!(!accessible_dri_render_device_exists(dir.path()));

        fs::write(dir.path().join("renderD128"), b"render").expect("write renderD128");
        assert!(accessible_dri_render_device_exists(dir.path()));
    }

    fn film() -> Option<HistoryItem> {
        Some(crate::tests::recents_fixture_item("film", "/media"))
    }

    /// Let the disk answer what `cache` has asked.
    fn answered(cache: &PlaybackPosterCache) {
        assert!(cache.questions.settle(Duration::from_secs(20)));
    }

    #[test]
    fn playback_poster_cache_avoids_repeated_lookups_during_steady_playback() {
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let mut cache = PlaybackPosterCache::new(move |_| {
            let number = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some((format!("/cache/poster-{number}.jpg"), None))
        });
        let mut shown = |generation, finished, changed| {
            cache.resolve(true, generation, finished, changed, film);
            answered(&cache);
            let poster = cache.resolve(true, generation, finished, false, film);
            let lookups = asked.load(std::sync::atomic::Ordering::SeqCst);
            (poster.unwrap(), lookups)
        };

        // Steady-state 200 ms polls with unchanged source and poster counter do zero I/O.
        for _ in 0..20 {
            assert_eq!(shown(1, 0, false), ("/cache/poster-0.jpg".to_owned(), 1));
        }
        // URL poster arrival or background poster completion invalidates the cache.
        assert_eq!(shown(1, 0, true), ("/cache/poster-1.jpg".to_owned(), 2));
        assert_eq!(shown(1, 1, false), ("/cache/poster-2.jpg".to_owned(), 3));
        // Source switch and return to idle both invalidate the cache.
        assert_eq!(shown(2, 1, false), ("/cache/poster-3.jpg".to_owned(), 4));
        assert_eq!(cache.resolve(false, 2, 1, false, film), None);
        answered(&cache);
        assert_eq!(cache.resolve(true, 3, 1, false, || None), None);
        answered(&cache);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 4);
    }

    #[test]
    fn the_poster_of_what_plays_never_waits_for_its_disk_and_comes_only_to_its_own_film() {
        let (disk, answers) = mpsc::channel::<&str>();
        let answers = Mutex::new(answers);
        let (begin, begun) = mpsc::channel();
        let mut cache = PlaybackPosterCache::new(move |_| {
            let _ = begin.send(());
            let answer = answers.lock().unwrap();
            let poster = answer.recv_timeout(Duration::from_secs(60)).ok()?;
            Some((poster.to_owned(), None))
        });
        // The disk is silent: this returns all the same.
        assert_eq!(cache.resolve(true, 1, 0, false, film), None);
        let patience = Duration::from_secs(20);
        begun.recv_timeout(patience).expect("the disk is asked");
        // Another film is open when it wakes up.
        assert_eq!(cache.resolve(true, 2, 0, false, film), None);
        disk.send("/cache/first.jpg").unwrap();
        begun.recv_timeout(patience).expect("the other film's turn");
        let poster = cache.resolve(true, 2, 0, false, film);
        assert_eq!(poster, None, "it is the poster of the film before");
        disk.send("/cache/second.jpg").unwrap();
        answered(&cache);
        let poster = cache.resolve(true, 2, 0, false, film);
        assert_eq!(poster.as_deref(), Some("/cache/second.jpg"));
        // A new one is looked for, and the one that is there stays meanwhile.
        let poster = cache.resolve(true, 2, 0, true, film);
        assert_eq!(poster.as_deref(), Some("/cache/second.jpg"));
    }

    #[test]
    fn a_poster_replaced_during_playback_is_a_new_picture_for_the_bar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("poster.jpg");
        let write_frame = |shade| {
            image::RgbImage::from_pixel(2, 2, image::Rgb([shade; 3]))
                .save(&path)
                .unwrap();
        };
        write_frame(10);
        let mut cache = PlaybackPosterCache::default();
        let row = || {
            let mut item = film()?;
            item.poster_path = path.to_str().map(str::to_owned);
            Some(item)
        };
        let mut shown = |changed| {
            cache.resolve(true, 1, 0, changed, row);
            answered(&cache);
            (cache.resolve(true, 1, 0, false, row), cache.texture.clone())
        };
        let before = shown(false);
        assert_eq!(before.0.as_deref(), path.to_str());
        assert!(before.1.is_some(), "GTK receives decoded artwork");
        write_frame(200);
        let after = shown(true);
        assert_eq!(before.0, after.0);
        assert_ne!(before, after);
    }

    #[test]
    fn sync_playback_subtitle_position_updates_mpv_asynchronously_on_chrome_edges() {
        let mut mpv = Mpv::new().expect("libmpv must be loadable");
        mpv.start_event_pump_without_audio_devices();
        let snapshot = Cell::new(None);

        // Chrome revealed lifts subtitles above the OSC.
        sync_playback_subtitle_position(&mpv, &snapshot, 88.0, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while mpv
            .subtitle_position()
            .ok()
            .flatten()
            .is_none_or(|pos| (pos - 88.0).abs() >= 0.01)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            mpv.subtitle_position()
                .ok()
                .flatten()
                .is_some_and(|pos| (pos - 88.0).abs() < 0.01)
        );

        // Chrome auto-hide restores baseline without blocking the main thread.
        sync_playback_subtitle_position(&mpv, &snapshot, 100.0, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while mpv
            .subtitle_position()
            .ok()
            .flatten()
            .is_none_or(|pos| (pos - 100.0).abs() >= 0.01)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            mpv.subtitle_position()
                .ok()
                .flatten()
                .is_some_and(|pos| (pos - 100.0).abs() < 0.01)
        );
        assert_eq!(snapshot.get(), Some(100_000));
    }
}

#[cfg(test)]
mod embed_parent_commit_tests {
    use super::*;
    use okp_mpv::{MpvEvent, VideoDimensions};

    #[test]
    fn a_video_output_that_starts_after_the_last_layout_still_gets_a_parent_commit() {
        // #771: the only commits of the embed parent used to follow GTK surface
        // layout. A cold launch whose VO started after the window had settled
        // left mpv's subsurface unmapped. The reconfig that follows VO creation
        // must itself commit the parent, with no layout behind it.
        let cold_launch = [
            MpvEvent::FileLoaded {
                video_dimensions: None,
            },
            MpvEvent::VideoReconfig {
                video_dimensions: Some(VideoDimensions {
                    width: 1920,
                    height: 1080,
                }),
            },
            MpvEvent::PlaybackRestart { path: None },
        ];
        let commits = cold_launch
            .iter()
            .filter(|event| event_needs_embed_parent_commit(event))
            .count();
        assert_eq!(commits, 2);
        assert!(event_needs_embed_parent_commit(&MpvEvent::VideoReconfig {
            video_dimensions: None,
        }));
    }

    #[test]
    fn engine_lifecycle_events_without_a_video_output_do_not_commit() {
        assert!(!event_needs_embed_parent_commit(&MpvEvent::Shutdown));
        assert!(!event_needs_embed_parent_commit(&MpvEvent::FileLoaded {
            video_dimensions: None,
        }));
    }
}

#[cfg(test)]
mod network_wait_tests {
    use super::*;
    use crate::tests::{on_gtk_thread, settle_main_loop};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// A film of 50 pictures a second. Its server sends three seconds, and the rest when told to.
    fn interrupted_film() -> (String, mpsc::Sender<()>) {
        const HEADER: &[u8] = b"YUV4MPEG2 W16 H16 F50:1 Ip A1:1 C420jpeg\n";
        let picture = [b"FRAME\n".as_slice(), &[128; 16 * 16 * 3 / 2]].concat();
        let film = [HEADER, &picture.repeat(3000)].concat();
        let sent_at_once = HEADER.len() + picture.len() * 150;
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a loopback port");
        let address = listener.local_addr().expect("its address");
        let (go_on, told) = mpsc::channel();
        thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("the engine connects");
            let request = BufReader::new(&socket);
            let head = request.lines().map_while(Result::ok);
            assert_ne!(head.take_while(|line| !line.is_empty()).count(), 0);
            let length = film.len();
            // The engine may close the connection as soon as the test is over.
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: video/x-raw-yuv\r\n\
                 Content-Length: {length}\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(&film[..sent_at_once]);
            if told.recv().is_ok() {
                let _ = socket.write_all(&film[sent_at_once..]);
            }
        });
        (format!("http://{address}/film.y4m"), go_on)
    }

    #[test]
    fn a_film_whose_server_falls_silent_waits_until_the_rest_arrives() {
        let (url, go_on) = interrupted_film();
        let silent = [("vo", "null"), ("ao", "null")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let mut mpv = Mpv::new_with_options("no", &silent).expect("libmpv is required");
        mpv.start_event_pump_without_audio_devices();
        mpv.load_url(&url).expect("the engine takes the address");
        let state = Rc::new(RefCell::new(PlayerState {
            mpv: Some(mpv),
            current_url: Some(url),
            media_load_state: network_media::MediaLoadState::Loading,
            ..PlayerState::default()
        }));
        // Polls the engine until it plays, or stands paused, with a line like `expected`.
        let until = |what: &str, expected: &dyn Fn(PlaybackState, Option<&str>) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                let (playback, loaded) = {
                    let state = state.borrow();
                    let mpv = state.mpv.as_ref().expect("the engine");
                    let events = mpv.take_lifecycle_events();
                    let loaded = events
                        .iter()
                        .any(|event| matches!(event, okp_mpv::MpvEvent::FileLoaded { .. }));
                    (mpv.observed_playback_state(), loaded)
                };
                if loaded {
                    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
                }
                let shown = poll_presented_playback(&state, Some(playback)).expect("a playback");
                let line = state.borrow().buffering_line.clone();
                if expected(shown, line.as_deref()) {
                    return shown.time_pos.unwrap_or_default();
                }
                assert!(
                    Instant::now() < deadline,
                    "never happened: {what}; {shown:?} {line:?}"
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        let set_paused = |paused| {
            let state = state.borrow();
            let mpv = state.mpv.as_ref().expect("the engine");
            mpv.set_paused(paused).expect("the engine takes a pause");
        };
        let waits = |line: Option<&str>| line.is_some_and(|line| line.starts_with("Buffering"));

        until("the film plays without a word", &|playback, line| {
            playback.time_pos.is_some_and(|time| time > 0.5) && line.is_none()
        });
        let stopped_at = until("the wait is named", &|_, line| waits(line));
        assert!(stopped_at > 1.0, "it named a wait at {stopped_at}");
        set_paused(true);
        until("a pause ends the notice", &|playback, line| {
            playback.paused && line.is_none()
        });
        set_paused(false);
        until("playing on names the wait again", &|playback, line| {
            !playback.paused && waits(line)
        });
        go_on.send(()).expect("the server waits");
        until("the film goes on without a word", &|playback, line| {
            playback
                .time_pos
                .is_some_and(|time| time > stopped_at + 0.5)
                && line.is_none()
        });
    }

    fn streaming() -> PlayerState {
        PlayerState {
            current_url: Some("https://example.com/film.mkv".to_owned()),
            media_load_state: network_media::MediaLoadState::Playing,
            ..PlayerState::default()
        }
    }

    fn unpaused() -> Option<PlaybackState> {
        Some(PlaybackState::default())
    }

    fn paused() -> Option<PlaybackState> {
        Some(PlaybackState {
            paused: true,
            ..PlaybackState::default()
        })
    }

    fn refilling() -> PlaybackDiagnostics {
        PlaybackDiagnostics {
            core_idle: true,
            paused_for_cache: true,
            cache_buffering_state: Some(45),
            ..PlaybackDiagnostics::default()
        }
    }

    /// A remote seek: libmpv's last refill is over, but it still reports how full it got.
    fn seeking() -> PlaybackDiagnostics {
        PlaybackDiagnostics {
            core_idle: true,
            seeking: true,
            cache_buffering_state: Some(100),
            ..PlaybackDiagnostics::default()
        }
    }

    #[test]
    fn a_second_of_waiting_names_the_wait_only_for_a_stream_that_should_play() {
        let line = |mut state: PlayerState, playback, engine: PlaybackDiagnostics| {
            let start = Instant::now();
            for poll in 0..=5 {
                let now = start + Duration::from_millis(200) * poll;
                follow_network_wait(&mut state, playback, &engine, now);
            }
            state.buffering_line
        };
        assert_eq!(
            line(streaming(), unpaused(), refilling()).as_deref(),
            Some("Buffering 45%")
        );
        assert_eq!(
            line(streaming(), unpaused(), seeking()).as_deref(),
            Some("Buffering…")
        );
        assert_eq!(
            line(streaming(), unpaused(), PlaybackDiagnostics::default()),
            None
        );
        assert_eq!(line(streaming(), paused(), refilling()), None);
        let cached = PlayerState {
            replay_engine_path: Some(PathBuf::from("/cache/film.mkv")),
            ..streaming()
        };
        assert_eq!(line(cached, unpaused(), seeking()), None);
        let failed = PlayerState {
            media_load_state: network_media::MediaLoadState::Failed,
            ..streaming()
        };
        assert_eq!(line(failed, unpaused(), seeking()), None);
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_film_that_waits_for_the_network_says_so_on_the_canvas() {
        on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                history: history::HistoryStore::open_test(root.path().join("history.json")),
                ..streaming()
            }));
            let window = gtk::ApplicationWindow::builder()
                .default_width(1000)
                .default_height(700)
                .build();
            let toast = Rc::new(StatusToast::new());
            let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
            let cues = MediaStateOverlay::new(&window, Rc::clone(&state), toast);
            let canvas = gtk::Overlay::new();
            canvas.set_child(Some(&gtk::DrawingArea::new()));
            canvas.add_overlay(surface.widget());
            canvas.add_overlay(cues.widget());
            window.set_child(Some(&canvas));
            window.present();
            surface.set_has_media(true);

            let start = Instant::now();
            // What a poll `at` milliseconds after the first leaves on the canvas.
            let poll = |at: u64, playback, engine: PlaybackDiagnostics| {
                follow_network_wait(
                    &mut state.borrow_mut(),
                    playback,
                    &engine,
                    start + Duration::from_millis(at),
                );
                let layers = current_canvas_layers(&state, &surface, false, true, playback);
                update_media_state_surface(&state, layers, &cues);
                settle_main_loop(20);
                assert!(!cues.revealer.can_target(), "a press must reach the film");
                cues.stack
                    .visible_child_name()
                    .filter(|_| cues.revealer.reveals_child())
                    .map(|page| match page.as_str() {
                        "loading" => cues.loading_label.text().to_string(),
                        page => page.to_owned(),
                    })
            };
            assert_eq!(poll(0, unpaused(), refilling()), None);
            assert_eq!(
                poll(200, unpaused(), refilling()).as_deref(),
                Some("Buffering 45%")
            );
            assert!(cues.spinner.is_mapped() && cues.spinner.is_spinning());
            assert_eq!(poll(400, paused(), refilling()).as_deref(), Some("paused"));
            assert_eq!(poll(600, unpaused(), refilling()), None);
            assert_eq!(
                poll(800, unpaused(), refilling()).as_deref(),
                Some("Buffering 45%")
            );
            let running = PlaybackDiagnostics::default();
            assert_eq!(poll(1000, unpaused(), running), None);
            window.destroy();
        });
    }
}

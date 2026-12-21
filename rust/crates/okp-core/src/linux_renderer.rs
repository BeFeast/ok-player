//! Pure renderer policy for Linux package environments.
//!
//! The GTK shell observes package and device facts, while the decision and
//! remediation text remain portable and unit-testable.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LinuxRendererMode {
    #[default]
    Automatic,
    FlatpakSoftwareNoDri,
    WaylandSoftwareNoDri,
}

impl LinuxRendererMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::FlatpakSoftwareNoDri | Self::WaylandSoftwareNoDri => "software-no-dri",
        }
    }

    pub const fn requires_software_surface(self) -> bool {
        matches!(
            self,
            Self::FlatpakSoftwareNoDri | Self::WaylandSoftwareNoDri
        )
    }

    pub const fn mpv_hwdec_override(self) -> Option<&'static str> {
        match self {
            Self::Automatic => None,
            Self::FlatpakSoftwareNoDri | Self::WaylandSoftwareNoDri => Some("no"),
        }
    }

    pub const fn environment_overrides(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Automatic | Self::WaylandSoftwareNoDri => &[],
            Self::FlatpakSoftwareNoDri => &[("GSK_RENDERER", "cairo")],
        }
    }
}

pub const fn select_linux_renderer(
    flatpak: bool,
    dri_accessible: bool,
    automatic_wayland: bool,
) -> LinuxRendererMode {
    if dri_accessible {
        LinuxRendererMode::Automatic
    } else if flatpak {
        LinuxRendererMode::FlatpakSoftwareNoDri
    } else if automatic_wayland {
        LinuxRendererMode::WaylandSoftwareNoDri
    } else {
        LinuxRendererMode::Automatic
    }
}

/// Whether passing a native `wl_display` handle to libmpv for Wayland VA-API
/// interop is safe and useful.
///
/// On older `libva-wayland` stacks (such as Ubuntu 24.04's libva 1.20),
/// probing VA-API on a Wayland display without an accessible DRI render node
/// (`/dev/dri/renderD*`) or under software GL can SIGSEGV inside
/// `libva-wayland.so.2` (#1164).
pub const fn allow_wayland_vaapi_interop(
    render_device_accessible: bool,
    software_gl_forced: bool,
) -> bool {
    render_device_accessible && !software_gl_forced
}

/// Whether a Wayland video backend request should take the automatic path,
/// including its no-DRI software surface and GtkGLArea fallback.
///
/// An explicit native request can only start when
/// [`allow_wayland_vaapi_interop`] holds. Otherwise the plane refuses to start
/// and the launch item is dropped without an error. On Mesa software EGL, the
/// older plane aborted the process from the render thread's buffer swap (#1174).
/// The check is deterministic before GTK builds the window, so such a request
/// takes the automatic path instead.
pub const fn wayland_backend_uses_automatic_path(
    native_requested: bool,
    automatic: bool,
    native_interop_allowed: bool,
) -> bool {
    automatic || (native_requested && !native_interop_allowed)
}

/// Whether the native Wayland plane should hand video to mpv's `dmabuf-wayland`
/// output rather than to the OpenGL render API.
///
/// That output presents only VA-API or DRM PRIME surfaces and uploads
/// software-decoded frames to VA-API, so it needs a VA display that
/// initializes. Without one (a GPU desktop with no VA driver installed) mpv
/// cannot build the video chain even with `hwdec=no`, drops the video track,
/// and a source without audio ends with `MPV_ERROR_NOTHING_TO_PLAY` (#1227).
pub const fn use_wayland_dmabuf_output(vaapi_display_initializes: bool) -> bool {
    vaapi_display_initializes
}

/// Whether the active Wayland compositor is safe for mpv's nested `dmabuf-wayland`
/// subsurface rather than the direct native Wayland/EGL OpenGL render API.
///
/// Hyprland renders the grandchild `dmabuf-wayland` subsurface beneath GTK's
/// content origin black while audio advances, whereas the native Wayland/EGL
/// render plane (still hardware VA-API decoded on the GPU) presents frames
/// reliably at both integer and fractional scales.
///
/// KWin (KDE Plasma) is kept off the DMA-BUF plane as well: with that output mpv
/// hands the compositor a YUV buffer and KWin does the YUV-to-RGB conversion. The
/// Wayland image description carries primaries and transfer but no matrix or
/// range, so on some launches KWin converts a BT.709 clip with the BT.601 default
/// and the whole picture turns red (#772). On the OpenGL render API mpv converts
/// the frame itself with the tagged matrix and the compositor only receives RGB.
///
/// `OKP_WAYLAND_DMABUF` (`0`/`1`, `false`/`true`) can override the compositor
/// policy for testing.
#[must_use]
pub fn use_wayland_dmabuf_output_for_compositor(
    vaapi_display_initializes: bool,
    current_desktop: Option<&str>,
    session_desktop: Option<&str>,
    hyprland_signature_present: bool,
    kde_full_session: bool,
    env_override: Option<&str>,
) -> bool {
    if !use_wayland_dmabuf_output(vaapi_display_initializes) {
        return false;
    }
    if let Some(raw) = env_override.map(str::trim) {
        if raw == "1" || raw.eq_ignore_ascii_case("true") || raw.eq_ignore_ascii_case("on") {
            return true;
        }
        if raw == "0" || raw.eq_ignore_ascii_case("false") || raw.eq_ignore_ascii_case("off") {
            return false;
        }
    }
    let mentions = |names: &[&str]| {
        [current_desktop, session_desktop]
            .into_iter()
            .flatten()
            .any(|value| {
                value.split(':').any(|part| {
                    let part = part.trim();
                    names.iter().any(|name| part.eq_ignore_ascii_case(name))
                })
            })
    };
    let hyprland = hyprland_signature_present || mentions(&["hyprland"]);
    let kwin = kde_full_session || mentions(&KWIN_DESKTOP_NAMES);
    !(hyprland || kwin)
}

/// `XDG_CURRENT_DESKTOP` / `XDG_SESSION_DESKTOP` entries that mean KWin composites
/// the session: `KDE` from Plasma, the session names Plasma's Wayland session files
/// use, and `KWin` for a bare KWin session.
const KWIN_DESKTOP_NAMES: [&str; 4] = ["kde", "plasma", "plasmawayland", "kwin"];

/// OpenGL `GL_RENDERER` strings that name CPU rasterizers (Mesa llvmpipe,
/// softpipe or swrast, SwiftShader). Playback through libmpv's OpenGL VO on
/// these stacks can intermittently paint a black texture while audio advances
/// (#1243).
pub fn is_software_gl_renderer(renderer: &str) -> bool {
    let renderer = renderer.to_ascii_lowercase();
    [
        "llvmpipe",
        "softpipe",
        "swrast",
        "software rasterizer",
        "swiftshader",
    ]
    .iter()
    .any(|name| renderer.contains(name))
}

/// libmpv GPU options that stabilize the OpenGL renderer on CPU rasterizers.
pub const SOFTWARE_GL_MPV_WORKAROUNDS: &[(&str, &str)] = &[
    ("opengl-pbo", "no"),
    ("fbo-format", "rgba8"),
    ("gpu-dumb-mode", "yes"),
];

/// Prepend only missing software GL defaults. User options are ordered and
/// may repeat, e.g. each `vf-add` appends another filter.
pub fn merge_software_gl_mpv_options(
    options: &[(String, String)],
    active: bool,
) -> Vec<(String, String)> {
    if !active {
        return options.to_vec();
    }
    SOFTWARE_GL_MPV_WORKAROUNDS
        .iter()
        .filter(|(name, _)| !options.iter().any(|(key, _)| key == *name))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .chain(options.iter().cloned())
        .collect()
}

/// Whether GTK 4 will select the X11 backend from the startup environment.
///
/// Mirrors GDK's `GDK_BACKEND` comma-separated preference list and its default
/// Wayland-before-X11 order so callers can apply X11-only startup workarounds
/// before `gtk::init` without affecting Wayland sessions.
pub fn targets_x11_backend(
    gdk_backend: Option<&str>,
    wayland_available: bool,
    x11_available: bool,
) -> bool {
    let default_is_x11 = !wayland_available && x11_available;
    let Some(list) = gdk_backend.map(str::trim).filter(|s| !s.is_empty()) else {
        return default_is_x11;
    };
    for token in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if token.eq_ignore_ascii_case("x11") {
            if x11_available {
                return true;
            }
        } else if token.eq_ignore_ascii_case("wayland") {
            if wayland_available {
                return false;
            }
        } else if token == "*" {
            return default_is_x11;
        }
    }
    false
}

/// Value to write to `GDK_DISABLE` on X11 when no explicit `GSK_RENDERER` is
/// configured (#1284).
///
/// GTK 4.16+ already skips Vulkan as the primary renderer on X11 ("platform is
/// not Wayland") and prefers OpenGL (`GskGLRenderer`). When OpenGL falls back
/// to a CPU rasterizer (`llvmpipe`, e.g. under Xvfb or
/// `LIBGL_ALWAYS_SOFTWARE=1`), GTK rejects primary GL and falls through to
/// Vulkan as a fallback — opening whichever Vulkan ICD is installed against an
/// X11 display that cannot present Vulkan swapchains reliably, causing
/// `VK_ERROR_DEVICE_LOST` / black screens or `VK_ERROR_OUT_OF_DATE_KHR`
/// streaks.
///
/// Disabling GDK's Vulkan fallback on X11 keeps hardware-backed X11 on its
/// default hardware `GskGLRenderer`, leaves Wayland untouched, honors any
/// explicit `GSK_RENDERER` override, and lets software X11 fall through
/// cleanly to `GskGLRenderer` (or Cairo).
pub fn x11_gdk_disable_override(
    gdk_backend: Option<&str>,
    wayland_available: bool,
    x11_available: bool,
    gsk_renderer: Option<&str>,
    existing_gdk_disable: Option<&str>,
) -> Option<String> {
    if !targets_x11_backend(gdk_backend, wayland_available, x11_available) {
        return None;
    }
    if gsk_renderer.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }
    let existing = existing_gdk_disable.map(str::trim).unwrap_or("");
    let already_disabled = existing
        .split(|c: char| c == ',' || c == ':' || c.is_ascii_whitespace())
        .filter(|token| !token.is_empty())
        .any(|token| token.eq_ignore_ascii_case("vulkan") || token.eq_ignore_ascii_case("all"));
    if already_disabled {
        return None;
    }
    if existing.is_empty() {
        Some("vulkan".to_owned())
    } else {
        Some(format!("{existing},vulkan"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpak_without_dri_selects_cpu_software_surface() {
        let mode = select_linux_renderer(true, false, false);

        assert_eq!(mode, LinuxRendererMode::FlatpakSoftwareNoDri);
        assert!(mode.requires_software_surface());
        assert_eq!(mode.mpv_hwdec_override(), Some("no"));
        assert_eq!(mode.environment_overrides(), &[("GSK_RENDERER", "cairo")]);
    }

    #[test]
    fn accelerated_wayland_and_other_non_flatpak_displays_keep_their_backend() {
        for (flatpak, dri_accessible, automatic_wayland) in [
            (true, true, true),
            (false, true, true),
            (false, false, false),
        ] {
            let mode = select_linux_renderer(flatpak, dri_accessible, automatic_wayland);

            assert_eq!(mode, LinuxRendererMode::Automatic);
            assert!(!mode.requires_software_surface());
            assert_eq!(mode.mpv_hwdec_override(), None);
            assert!(mode.environment_overrides().is_empty());
        }
    }

    #[test]
    fn automatic_wayland_without_dri_selects_libmpv_software_rendering() {
        let mode = select_linux_renderer(false, false, true);

        assert_eq!(mode, LinuxRendererMode::WaylandSoftwareNoDri);
        assert!(mode.requires_software_surface());
        assert_eq!(mode.mpv_hwdec_override(), Some("no"));
        assert!(mode.environment_overrides().is_empty());
    }

    #[test]
    fn wayland_without_dri_never_starts_the_native_plane() {
        // #1174: headless GNOME Wayland, no /dev/dri, LIBGL_ALWAYS_SOFTWARE.
        for software_gl_forced in [false, true] {
            let interop = allow_wayland_vaapi_interop(false, software_gl_forced);
            for (native_requested, automatic) in [(true, true), (true, false)] {
                let automatic_path =
                    wayland_backend_uses_automatic_path(native_requested, automatic, interop);
                assert!(automatic_path, "native={native_requested} auto={automatic}");
                assert_eq!(
                    select_linux_renderer(false, false, automatic_path),
                    LinuxRendererMode::WaylandSoftwareNoDri
                );
            }
        }
    }

    #[test]
    fn explicit_backend_requests_survive_when_they_can_start() {
        // Hardware Wayland keeps an explicit native plane.
        assert!(!wayland_backend_uses_automatic_path(
            true,
            false,
            allow_wayland_vaapi_interop(true, false)
        ));
        // An explicit GtkGLArea request is honored with or without DRI.
        for interop in [false, true] {
            assert!(!wayland_backend_uses_automatic_path(false, false, interop));
        }
        // Forced software GL with a render node uses the automatic native
        // attempt and falls back to GtkGLArea; no software surface is chosen.
        let automatic_path = wayland_backend_uses_automatic_path(
            true,
            false,
            allow_wayland_vaapi_interop(true, true),
        );
        assert!(automatic_path);
        assert_eq!(
            select_linux_renderer(false, true, automatic_path),
            LinuxRendererMode::Automatic
        );
    }

    #[test]
    fn wayland_dmabuf_output_requires_an_initialized_vaapi_display() {
        assert!(use_wayland_dmabuf_output(true));
        assert!(!use_wayland_dmabuf_output(false));
    }

    #[test]
    fn wayland_dmabuf_output_is_disabled_on_hyprland_unless_overridden() {
        assert!(!use_wayland_dmabuf_output_for_compositor(
            true,
            Some("Hyprland"),
            None,
            false,
            false,
            None,
        ));
        assert!(!use_wayland_dmabuf_output_for_compositor(
            true,
            None,
            Some("hyprland"),
            false,
            false,
            None,
        ));
        assert!(!use_wayland_dmabuf_output_for_compositor(
            true,
            Some("wlroots"),
            None,
            true,
            false,
            None,
        ));
        assert!(use_wayland_dmabuf_output_for_compositor(
            true,
            Some("GNOME"),
            Some("gnome"),
            false,
            false,
            None,
        ));
        assert!(use_wayland_dmabuf_output_for_compositor(
            true,
            Some("Hyprland"),
            None,
            true,
            false,
            Some("1"),
        ));
        assert!(!use_wayland_dmabuf_output_for_compositor(
            true,
            Some("GNOME"),
            None,
            false,
            false,
            Some("0"),
        ));
        assert!(!use_wayland_dmabuf_output_for_compositor(
            false,
            Some("GNOME"),
            None,
            false,
            false,
            Some("1"),
        ));
    }

    #[test]
    #[test]
    fn wayland_dmabuf_output_is_disabled_on_kwin_unless_overridden() {
        // Plasma's own desktop names, in either variable, any case, inside a list.
        for (current, session) in [
            (Some("KDE"), None),
            (None, Some("KDE")),
            (None, Some("plasma")),
            (None, Some("plasmawayland")),
            (Some("KWin"), None),
            (Some("ubuntu:KDE"), None),
        ] {
            assert!(
                !use_wayland_dmabuf_output_for_compositor(
                    true, current, session, false, false, None
                ),
                "KWin must get RGB from mpv, not a YUV plane: {current:?} / {session:?}"
            );
        }
        // KDE_FULL_SESSION alone is enough when the desktop variables are missing.
        assert!(!use_wayland_dmabuf_output_for_compositor(
            true, None, None, false, true, None,
        ));
        // Names that merely contain the letters do not match.
        assert!(use_wayland_dmabuf_output_for_compositor(
            true,
            Some("kdesktop-like"),
            Some("gnome"),
            false,
            false,
            None,
        ));
        // The testing override still forces the DMA-BUF plane on KWin.
        assert!(use_wayland_dmabuf_output_for_compositor(
            true,
            Some("KDE"),
            Some("plasma"),
            false,
            true,
            Some("1"),
        ));
        // And GNOME keeps zero-copy DMA-BUF output.
        assert!(use_wayland_dmabuf_output_for_compositor(
            true,
            Some("GNOME"),
            Some("gnome"),
            false,
            false,
            None,
        ));
    }

    #[test]
    fn wayland_vaapi_interop_requires_accessible_render_device_and_hardware_gl() {
        assert!(allow_wayland_vaapi_interop(true, false));
        assert!(!allow_wayland_vaapi_interop(false, false));
        assert!(!allow_wayland_vaapi_interop(true, true));
        assert!(!allow_wayland_vaapi_interop(false, true));
    }

    #[test]
    fn software_gl_renderer_names_cpu_rasterizers_only() {
        for renderer in [
            "llvmpipe (LLVM 20.1.2, 256 bits)",
            "softpipe",
            "Software Rasterizer",
            "Mesa X11 swrast",
            "Google SwiftShader",
        ] {
            assert!(is_software_gl_renderer(renderer), "{renderer}");
        }
        for renderer in [
            "Mesa Intel(R) UHD Graphics 620 (KBL GT2)",
            "AMD Radeon RX 6600 (radeonsi, navi23, LLVM 17.0.6, DRM 3.54)",
            "NVIDIA GeForce RTX 3060/PCIe/SSE2",
            "virgl (Mesa)",
            "zink Vulkan 1.3(NVIDIA GeForce RTX 3060 (NVIDIA_PROPRIETARY))",
            "",
        ] {
            assert!(!is_software_gl_renderer(renderer), "{renderer}");
        }
    }

    #[test]
    fn software_gl_defaults_preserve_user_overrides_and_repeated_filters_in_order() {
        let user = vec![
            ("vf-add".into(), "hflip".into()),
            ("opengl-pbo".into(), "yes".into()),
            ("vf-add".into(), "vflip".into()),
        ];
        let merged = merge_software_gl_mpv_options(&user, true);
        assert_eq!(
            merged,
            vec![
                ("fbo-format".into(), "rgba8".into()),
                ("gpu-dumb-mode".into(), "yes".into()),
                ("vf-add".into(), "hflip".into()),
                ("opengl-pbo".into(), "yes".into()),
                ("vf-add".into(), "vflip".into()),
            ]
        );
        assert_eq!(merge_software_gl_mpv_options(&user, false), user);
    }

    #[test]
    fn targets_x11_backend_matches_gdk_preference_order() {
        // Default order prefers Wayland when available, else X11.
        assert!(!targets_x11_backend(None, true, true));
        assert!(!targets_x11_backend(Some(""), true, true));
        assert!(targets_x11_backend(None, false, true));
        assert!(!targets_x11_backend(None, false, false));

        // Explicit GDK_BACKEND overrides default order.
        assert!(targets_x11_backend(Some("x11"), true, true));
        assert!(targets_x11_backend(Some("x11,wayland"), true, true));
        assert!(!targets_x11_backend(Some("wayland,x11"), true, true));
        assert!(targets_x11_backend(Some("wayland,x11"), false, true));
        assert!(!targets_x11_backend(Some("wayland"), false, true));
        assert!(!targets_x11_backend(Some("x11"), true, false));
        assert!(!targets_x11_backend(Some("broadway"), false, true));

        // Wildcard falls back to default order.
        assert!(targets_x11_backend(Some("broadway,*"), false, true));
        assert!(!targets_x11_backend(Some("broadway,*"), true, true));
    }

    #[test]
    fn x11_gdk_disable_override_disables_vulkan_only_on_default_x11() {
        assert_eq!(
            x11_gdk_disable_override(Some("x11"), false, true, None, None).as_deref(),
            Some("vulkan")
        );
        assert_eq!(
            x11_gdk_disable_override(None, false, true, None, None).as_deref(),
            Some("vulkan")
        );
        // Preserves existing GDK_DISABLE tokens.
        assert_eq!(
            x11_gdk_disable_override(Some("x11"), false, true, None, Some("gles-api")).as_deref(),
            Some("gles-api,vulkan")
        );
        // No-op when vulkan or all is already disabled.
        assert_eq!(
            x11_gdk_disable_override(Some("x11"), false, true, None, Some("color-mgmt:vulkan")),
            None
        );
        assert_eq!(
            x11_gdk_disable_override(Some("x11"), false, true, None, Some("all")),
            None
        );
        // Honors explicit GSK_RENDERER overrides (e.g. vulkan, gl, cairo).
        assert_eq!(
            x11_gdk_disable_override(Some("x11"), false, true, Some("vulkan"), None),
            None
        );
        assert_eq!(
            x11_gdk_disable_override(Some("x11"), false, true, Some("cairo"), None),
            None
        );
        // Never touches Wayland sessions.
        assert_eq!(x11_gdk_disable_override(None, true, true, None, None), None);
        assert_eq!(
            x11_gdk_disable_override(Some("wayland"), true, true, None, None),
            None
        );
    }
}

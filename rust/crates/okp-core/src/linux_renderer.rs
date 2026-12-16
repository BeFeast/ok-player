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
    fn wayland_dmabuf_output_requires_an_initialized_vaapi_display() {
        assert!(use_wayland_dmabuf_output(true));
        assert!(!use_wayland_dmabuf_output(false));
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
}

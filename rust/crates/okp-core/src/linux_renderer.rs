//! Pure renderer policy for Linux package environments.
//!
//! The GTK shell observes package and device facts, while the decision and
//! remediation text remain portable and unit-testable.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LinuxRendererMode {
    #[default]
    Automatic,
    SoftwareNoDri,
}

impl LinuxRendererMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::SoftwareNoDri => "software-no-dri",
        }
    }

    pub const fn requires_software_surface(self) -> bool {
        matches!(self, Self::SoftwareNoDri)
    }

    pub const fn mpv_hwdec_override(self) -> Option<&'static str> {
        match self {
            Self::Automatic => None,
            Self::SoftwareNoDri => Some("no"),
        }
    }

    pub const fn environment_overrides(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Automatic => &[],
            Self::SoftwareNoDri => &[("GSK_RENDERER", "cairo")],
        }
    }
}

pub const fn select_linux_renderer(flatpak: bool, dri_accessible: bool) -> LinuxRendererMode {
    if flatpak && !dri_accessible {
        LinuxRendererMode::SoftwareNoDri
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpak_without_dri_selects_cpu_software_surface() {
        let mode = select_linux_renderer(true, false);

        assert_eq!(mode, LinuxRendererMode::SoftwareNoDri);
        assert!(mode.requires_software_surface());
        assert_eq!(mode.mpv_hwdec_override(), Some("no"));
        assert_eq!(mode.environment_overrides(), &[("GSK_RENDERER", "cairo")]);
    }

    #[test]
    fn normal_dri_and_non_flatpak_installs_remain_automatic() {
        for (flatpak, dri_accessible) in [(true, true), (false, true), (false, false)] {
            let mode = select_linux_renderer(flatpak, dri_accessible);

            assert_eq!(mode, LinuxRendererMode::Automatic);
            assert!(!mode.requires_software_surface());
            assert_eq!(mode.mpv_hwdec_override(), None);
            assert!(mode.environment_overrides().is_empty());
        }
    }

    #[test]
    fn wayland_vaapi_interop_requires_accessible_render_device_and_hardware_gl() {
        assert!(allow_wayland_vaapi_interop(true, false));
        assert!(!allow_wayland_vaapi_interop(false, false));
        assert!(!allow_wayland_vaapi_interop(true, true));
        assert!(!allow_wayland_vaapi_interop(false, true));
    }
}

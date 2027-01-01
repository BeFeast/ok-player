//! Whether VA-API initializes on this machine's DRI render node (#1227).
//!
//! mpv's `dmabuf-wayland` output presents only frames that live in a VA-API or
//! DRM PRIME surface; software-decoded frames are uploaded to VA-API first. A
//! GPU desktop without a VA driver that initializes (Intel and AMD desktops
//! ship without one until `intel-media-va-driver` or `mesa-va-drivers` is
//! installed) therefore cannot build mpv's video chain on that output, even
//! with hardware decoding off: the video track is dropped and a file without
//! audio ends with `MPV_ERROR_NOTHING_TO_PLAY` (-16). The probe asks the same
//! libva the engine loads, once and off the main thread, so the native plane
//! can take the OpenGL render API instead.

use std::env;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// What the probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VaapiProbe {
    /// `vaInitialize` succeeded on this render node.
    Usable {
        node: PathBuf,
        major: i32,
        minor: i32,
        /// It has a decoder for the AV1 of YouTube.
        decodes_av1: bool,
    },
    /// No render node initialized VA-API; the text says why.
    Unavailable(String),
}

impl VaapiProbe {
    pub(crate) const fn is_usable(&self) -> bool {
        matches!(self, Self::Usable { .. })
    }

    pub(crate) const fn decodes_av1(&self) -> bool {
        matches!(
            self,
            Self::Usable {
                decodes_av1: true,
                ..
            }
        )
    }
}

static PROBE: OnceLock<VaapiProbe> = OnceLock::new();

/// Start the probe in the background so the first engine does not wait for a
/// VA driver to load. Later callers of [`probe`] block until it is done.
pub(crate) fn prefetch() {
    if std::thread::Builder::new()
        .name("okp-vaapi-probe".to_owned())
        .spawn(|| {
            probe();
        })
        .is_ok()
    {
        eprintln!("VA-API prefetch started");
    }
}

/// The process-wide answer, computed on first use.
pub(crate) fn probe() -> &'static VaapiProbe {
    PROBE.get_or_init(|| {
        let root = env::var_os("OKP_TEST_DRI_DEVICE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/dev/dri"));
        probe_render_nodes(&render_nodes(&root))
    })
}

/// Render nodes under `root`, in a stable order.
pub(crate) fn render_nodes(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut nodes: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        .map(|entry| entry.path())
        .collect();
    nodes.sort();
    nodes
}

fn probe_render_nodes(nodes: &[PathBuf]) -> VaapiProbe {
    if nodes.is_empty() {
        return VaapiProbe::Unavailable("no DRI render node".to_owned());
    }
    let api = match VaApi::load() {
        Ok(api) => api,
        Err(error) => return VaapiProbe::Unavailable(error),
    };
    let mut failures = Vec::new();
    for node in nodes {
        let file = match fs::OpenOptions::new().read(true).write(true).open(node) {
            Ok(file) => file,
            Err(error) => {
                failures.push(format!("{}: {error}", node.display()));
                continue;
            }
        };
        match api.initialize(file.as_raw_fd()) {
            Ok((major, minor, decodes_av1)) => {
                return VaapiProbe::Usable {
                    node: node.clone(),
                    major,
                    minor,
                    decodes_av1,
                };
            }
            Err(error) => failures.push(format!("{}: {error}", node.display())),
        }
    }
    VaapiProbe::Unavailable(failures.join("; "))
}

type VaDisplay = *mut c_void;
type VaMessageCallback = unsafe extern "C" fn(*mut c_void, *const c_char);
type VaGetDisplayDrm = unsafe extern "C" fn(c_int) -> VaDisplay;
type VaInitialize = unsafe extern "C" fn(VaDisplay, *mut c_int, *mut c_int) -> c_int;
type VaMaxNumber = unsafe extern "C" fn(VaDisplay) -> c_int;
type VaQueryConfigProfiles = unsafe extern "C" fn(VaDisplay, *mut c_int, *mut c_int) -> c_int;
type VaQueryConfigEntrypoints =
    unsafe extern "C" fn(VaDisplay, c_int, *mut c_int, *mut c_int) -> c_int;
type VaTerminate = unsafe extern "C" fn(VaDisplay) -> c_int;
type VaErrorStr = unsafe extern "C" fn(c_int) -> *const c_char;
type VaSetCallback = unsafe extern "C" fn(
    VaDisplay,
    Option<VaMessageCallback>,
    *mut c_void,
) -> Option<VaMessageCallback>;

/// The libva entry points the probe needs, from the libraries the engine uses.
struct VaApi {
    get_display_drm: VaGetDisplayDrm,
    initialize: VaInitialize,
    terminate: VaTerminate,
    max_num_profiles: VaMaxNumber,
    query_profiles: VaQueryConfigProfiles,
    max_num_entrypoints: VaMaxNumber,
    query_entrypoints: VaQueryConfigEntrypoints,
    error_str: Option<VaErrorStr>,
    set_error_callback: Option<VaSetCallback>,
    set_info_callback: Option<VaSetCallback>,
}

unsafe extern "C" fn discard_va_message(_context: *mut c_void, _message: *const c_char) {}

impl VaApi {
    fn load() -> Result<Self, String> {
        // The engine links both libraries, so these resolve to the copies it
        // already uses - the host's, or the AppImage's host fallback.
        let va = open_library(c"libva.so.2")?;
        let va_drm = open_library(c"libva-drm.so.2")?;
        unsafe {
            Ok(Self {
                get_display_drm: std::mem::transmute::<*mut c_void, VaGetDisplayDrm>(
                    required_symbol(va_drm, c"vaGetDisplayDRM")?,
                ),
                initialize: std::mem::transmute::<*mut c_void, VaInitialize>(required_symbol(
                    va,
                    c"vaInitialize",
                )?),
                terminate: std::mem::transmute::<*mut c_void, VaTerminate>(required_symbol(
                    va,
                    c"vaTerminate",
                )?),
                max_num_profiles: std::mem::transmute::<*mut c_void, VaMaxNumber>(required_symbol(
                    va,
                    c"vaMaxNumProfiles",
                )?),
                query_profiles: std::mem::transmute::<*mut c_void, VaQueryConfigProfiles>(
                    required_symbol(va, c"vaQueryConfigProfiles")?,
                ),
                max_num_entrypoints: std::mem::transmute::<*mut c_void, VaMaxNumber>(
                    required_symbol(va, c"vaMaxNumEntrypoints")?,
                ),
                query_entrypoints: std::mem::transmute::<*mut c_void, VaQueryConfigEntrypoints>(
                    required_symbol(va, c"vaQueryConfigEntrypoints")?,
                ),
                error_str: optional_symbol(va, c"vaErrorStr")
                    .map(|symbol| std::mem::transmute::<*mut c_void, VaErrorStr>(symbol)),
                set_error_callback: optional_symbol(va, c"vaSetErrorCallback")
                    .map(|symbol| std::mem::transmute::<*mut c_void, VaSetCallback>(symbol)),
                set_info_callback: optional_symbol(va, c"vaSetInfoCallback")
                    .map(|symbol| std::mem::transmute::<*mut c_void, VaSetCallback>(symbol)),
            })
        }
    }

    fn initialize(&self, fd: c_int) -> Result<(i32, i32, bool), String> {
        let display = unsafe { (self.get_display_drm)(fd) };
        if display.is_null() {
            return Err("vaGetDisplayDRM returned no display".to_owned());
        }
        // The engine reports VA problems itself; the probe stays quiet.
        unsafe {
            if let Some(set) = self.set_error_callback {
                set(display, Some(discard_va_message), std::ptr::null_mut());
            }
            if let Some(set) = self.set_info_callback {
                set(display, Some(discard_va_message), std::ptr::null_mut());
            }
        }
        let (mut major, mut minor) = (0, 0);
        let status = unsafe { (self.initialize)(display, &mut major, &mut minor) };
        let decodes_av1 = status == 0 && self.decodes_av1(display);
        unsafe {
            (self.terminate)(display);
        }
        if status == 0 {
            Ok((major, minor, decodes_av1))
        } else {
            Err(self.describe(status))
        }
    }

    fn decodes_av1(&self, display: VaDisplay) -> bool {
        // VAProfileAV1Profile0 and VAEntrypointVLD of va.h.
        const AV1_MAIN: c_int = 32;
        const DECODES: c_int = 1;
        let has = |most: c_int, wanted, query: &dyn Fn(*mut c_int, *mut c_int) -> c_int| {
            let mut all = vec![0; usize::try_from(most).unwrap_or(0)];
            let mut count = 0;
            let status = query(all.as_mut_ptr(), &mut count);
            let count = usize::try_from(count).unwrap_or(0);
            !all.is_empty() && status == 0 && all.iter().take(count).any(|it| *it == wanted)
        };
        unsafe {
            has((self.max_num_profiles)(display), AV1_MAIN, &|all, count| {
                (self.query_profiles)(display, all, count)
            }) && has(
                (self.max_num_entrypoints)(display),
                DECODES,
                &|all, count| (self.query_entrypoints)(display, AV1_MAIN, all, count),
            )
        }
    }

    fn describe(&self, status: c_int) -> String {
        let text = self.error_str.and_then(|error_str| {
            let text = unsafe { error_str(status) };
            (!text.is_null()).then(|| {
                unsafe { CStr::from_ptr(text) }
                    .to_string_lossy()
                    .into_owned()
            })
        });
        match text {
            Some(text) => format!("vaInitialize failed: {text} ({status})"),
            None => format!("vaInitialize failed ({status})"),
        }
    }
}

fn open_library(name: &CStr) -> Result<*mut c_void, String> {
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!("{} is unavailable", name.to_string_lossy()));
    }
    Ok(handle)
}

fn required_symbol(handle: *mut c_void, name: &CStr) -> Result<*mut c_void, String> {
    optional_symbol(handle, name)
        .ok_or_else(|| format!("{} is unavailable", name.to_string_lossy()))
}

fn optional_symbol(handle: *mut c_void, name: &CStr) -> Option<*mut c_void> {
    let symbol = unsafe { libc::dlsym(handle, name.as_ptr()) };
    (!symbol.is_null()).then_some(symbol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_nodes_lists_only_render_devices_in_order() {
        let root = tempfile::tempdir().expect("temporary DRI root");
        for name in ["renderD129", "card0", "renderD128", "by-path"] {
            fs::write(root.path().join(name), b"").expect("fixture device");
        }

        assert_eq!(
            render_nodes(root.path()),
            vec![
                root.path().join("renderD128"),
                root.path().join("renderD129")
            ]
        );
    }

    #[test]
    fn no_render_node_means_no_vaapi() {
        let root = tempfile::tempdir().expect("temporary DRI root");

        assert_eq!(
            probe_render_nodes(&render_nodes(root.path())),
            VaapiProbe::Unavailable("no DRI render node".to_owned())
        );
    }

    #[test]
    fn a_render_node_that_is_not_a_device_is_not_usable() {
        let root = tempfile::tempdir().expect("temporary DRI root");
        fs::write(root.path().join("renderD128"), b"").expect("fixture node");

        // Whether or not this machine has libva, a regular file never
        // initializes VA-API, and the probe says so instead of panicking.
        let probe = probe_render_nodes(&render_nodes(root.path()));
        assert!(!probe.is_usable(), "{probe:?}");
    }
}

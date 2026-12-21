use super::*;

use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

#[repr(C)]
struct NativePlaneOpaque {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Default)]
struct NativeFeedbackRecord {
    kind: u32,
    observed_monotonic_ns: u64,
    presented_ns: u64,
    sequence: u64,
    refresh_ns: u32,
    flags: u32,
    width: i32,
    height: i32,
}

unsafe extern "C" {
    fn okp_wayland_video_plane_create(
        display: *mut c_void,
        compositor: *mut c_void,
        parent_surface: *mut c_void,
        egl_display: *mut c_void,
        width: i32,
        height: i32,
        buffer_width: i32,
        buffer_height: i32,
        error: *mut c_char,
        error_length: usize,
    ) -> *mut NativePlaneOpaque;
    fn okp_wayland_video_parent(plane: *mut NativePlaneOpaque) -> *mut c_void;
    fn okp_wayland_video_position(plane: *mut NativePlaneOpaque, x: i32, y: i32);
    fn okp_wayland_video_commit_parent(plane: *mut NativePlaneOpaque);
    fn okp_wayland_video_plane_destroy(plane: *mut NativePlaneOpaque);
    fn okp_wayland_video_plane_make_current(plane: *mut NativePlaneOpaque) -> bool;
    fn okp_wayland_video_plane_release_current(plane: *mut NativePlaneOpaque) -> bool;
    fn okp_wayland_video_plane_swap(plane: *mut NativePlaneOpaque) -> bool;
    fn okp_wayland_video_plane_take_feedback(
        plane: *mut NativePlaneOpaque,
        record: *mut NativeFeedbackRecord,
    ) -> bool;
    fn okp_wayland_video_plane_resize(
        plane: *mut NativePlaneOpaque,
        width: i32,
        height: i32,
        buffer_width: i32,
        buffer_height: i32,
    );
    fn okp_wayland_video_plane_set_corner_radius(plane: *mut NativePlaneOpaque, radius: i32);
}

type GetDisplayHandle = unsafe extern "C" fn(*mut gdk::ffi::GdkDisplay) -> *mut c_void;
type GetSurfaceHandle = unsafe extern "C" fn(*mut gdk::ffi::GdkSurface) -> *mut c_void;

#[repr(C)]
#[derive(Default)]
struct GtkTimingRecord {
    render_sequence: u64,
    frame_counter: i64,
    observed_ns: u64,
    presented_ns: u64,
    output_sequence: u64,
    kind: u32,
    clock_id: u32,
    surface_id: u32,
    refresh_ns: u32,
    flags: u32,
}

unsafe extern "C" {
    fn okp_gtk_timing_create(display: *mut c_void, surface: *mut c_void) -> *mut c_void;
    fn okp_gtk_timing_request(owner: *mut c_void, sequence: u64, counter: i64) -> i32;
    fn okp_gtk_timing_take(owner: *mut c_void, record: *mut GtkTimingRecord) -> bool;
    fn okp_gtk_timing_destroy(owner: *mut c_void) -> u32;
}

/// GTK-main-thread owner of diagnostic protocol objects, never the GDK surface.
pub(crate) struct GtkPresentationTiming(NonNull<c_void>);

impl GtkPresentationTiming {
    pub(crate) fn create(widget: &impl IsA<gtk::Widget>) -> Result<Self, String> {
        use gtk::glib::translate::ToGlibPtr;
        let display = widget.display();
        if !is_wayland_display(display.type_().name()) {
            return Err("not-wayland".to_owned());
        }
        let surface = widget
            .native()
            .and_then(|native| native.surface())
            .ok_or_else(|| "surface-unavailable".to_owned())?;
        let get_display = resolve_display_symbol(c"gdk_wayland_display_get_wl_display")?;
        let get_surface = resolve_surface_symbol(c"gdk_wayland_surface_get_wl_surface")?;
        let pointer = unsafe {
            okp_gtk_timing_create(
                get_display(display.to_glib_none().0),
                get_surface(surface.to_glib_none().0),
            )
        };
        NonNull::new(pointer)
            .map(Self)
            .ok_or_else(|| "diagnostic-unavailable".to_owned())
    }

    pub(crate) fn finish(self) -> u32 {
        let cancelled = unsafe { okp_gtk_timing_destroy(self.0.as_ptr()) };
        std::mem::forget(self);
        cancelled
    }

    pub(crate) fn request(&mut self, sequence: u64, counter: i64) -> i32 {
        unsafe { okp_gtk_timing_request(self.0.as_ptr(), sequence, counter) }
    }

    pub(crate) fn drain(&mut self, recorder: &PresentationRecorder) {
        let mut record = GtkTimingRecord::default();
        while unsafe { okp_gtk_timing_take(self.0.as_ptr(), &mut record) } {
            let phase = match record.kind {
                1 => "presented",
                2 => "discarded",
                3 => "clock",
                4 => "unsupported",
                _ => "overflow",
            };
            recorder.record_gtk_timing(record.render_sequence, record.frame_counter, phase,
                serde_json::json!({
                    "clock_id": record.clock_id,
                    "clock_comparable": record.clock_id == 1,
                    "clock_status": if record.clock_id == 1 { "monotonic" } else { "unsupported-clock" },
                    "presented_ns": record.presented_ns,
                    "callback_observed_ns": record.observed_ns,
                    "output_sequence": record.output_sequence,
                    "refresh_ns": record.refresh_ns, "flags": record.flags,
                    "surface_id": record.surface_id, "surface_scope": "gtk-top-level",
                }));
        }
    }
}

impl Drop for GtkPresentationTiming {
    fn drop(&mut self) {
        unsafe { okp_gtk_timing_destroy(self.0.as_ptr()) };
    }
}

pub(crate) struct NativeVideoPlane {
    pointer: NonNull<NativePlaneOpaque>,
    width: AtomicI32,
    height: AtomicI32,
    buffer_width: AtomicI32,
    buffer_height: AtomicI32,
    applied_width: AtomicI32,
    applied_height: AtomicI32,
    applied_buffer_width: AtomicI32,
    applied_buffer_height: AtomicI32,
    alive: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeVideoGeometrySnapshot {
    pub(crate) requested_width: i32,
    pub(crate) requested_height: i32,
    pub(crate) requested_buffer_width: i32,
    pub(crate) requested_buffer_height: i32,
    pub(crate) applied_width: i32,
    pub(crate) applied_height: i32,
    pub(crate) applied_buffer_width: i32,
    pub(crate) applied_buffer_height: i32,
}

// SAFETY: after creation releases the EGL context from GTK's thread, all native
// resize/render/swap calls run on the dedicated render thread. Teardown joins
// that thread before GTK makes the context current again and destroys it.
unsafe impl Send for NativeVideoPlane {}
unsafe impl Sync for NativeVideoPlane {}

impl NativeVideoPlane {
    pub(crate) fn create(widget: &impl IsA<gtk::Widget>) -> Result<Arc<Self>, String> {
        use gtk::glib::translate::ToGlibPtr;

        // Deterministic live-Wayland QA hook for the automatic GtkGLArea
        // fallback. Production never sets this variable.
        if env::var_os("OKP_TEST_NATIVE_VIDEO_INIT_FAILURE").is_some() {
            return Err("forced native video initialization failure".to_owned());
        }

        let display = widget.display();
        if !is_wayland_display(display.type_().name()) {
            return Err("the active GDK display is not Wayland".to_owned());
        }
        let native = widget
            .native()
            .ok_or_else(|| "the video host has no GtkNative root".to_owned())?;
        let surface = native
            .surface()
            .ok_or_else(|| "the GTK window has no realized GDK surface".to_owned())?;

        let get_wl_display = resolve_display_symbol(c"gdk_wayland_display_get_wl_display")?;
        let get_wl_compositor = resolve_display_symbol(c"gdk_wayland_display_get_wl_compositor")?;
        let get_egl_display = resolve_display_symbol(c"gdk_wayland_display_get_egl_display")?;
        let get_wl_surface = resolve_surface_symbol(c"gdk_wayland_surface_get_wl_surface")?;

        let display_pointer = unsafe { get_wl_display(display.to_glib_none().0) };
        let compositor_pointer = unsafe { get_wl_compositor(display.to_glib_none().0) };
        let egl_display_pointer = unsafe { get_egl_display(display.to_glib_none().0) };
        let parent_surface_pointer = unsafe { get_wl_surface(surface.to_glib_none().0) };
        let width = widget.width().max(1);
        let height = widget.height().max(1);
        let render_size = native_render_size(width, height, native_surface_scale(widget));
        let mut error = [0_i8; 256];
        let pointer = NonNull::new(unsafe {
            okp_wayland_video_plane_create(
                display_pointer,
                compositor_pointer,
                parent_surface_pointer,
                egl_display_pointer,
                width,
                height,
                render_size.width,
                render_size.height,
                error.as_mut_ptr(),
                error.len(),
            )
        })
        .ok_or_else(|| c_error(&error))?;

        let plane = Arc::new(Self {
            pointer,
            width: AtomicI32::new(width),
            height: AtomicI32::new(height),
            buffer_width: AtomicI32::new(render_size.width),
            buffer_height: AtomicI32::new(render_size.height),
            applied_width: AtomicI32::new(width),
            applied_height: AtomicI32::new(height),
            applied_buffer_width: AtomicI32::new(render_size.width),
            applied_buffer_height: AtomicI32::new(render_size.height),
            alive: AtomicBool::new(true),
        });
        // The GTK content may stay the same size while the surface gains
        // or loses its shadow. Follow the surface layout, including that case.
        let position = |plane: &Self, native: &gtk::Native| {
            let (x, y) = native.surface_transform();
            // SAFETY: only the GTK thread touches the parent subsurface, and
            // the live plane owns it until the last strong reference drops.
            unsafe {
                okp_wayland_video_position(
                    plane.pointer.as_ptr(),
                    x.round() as i32,
                    y.round() as i32,
                )
            };
        };
        position(&plane, &native);
        let weak = Arc::downgrade(&plane);
        let native = native.downgrade();
        surface.connect_layout(move |_, _, _| {
            if let (Some(plane), Some(native)) = (weak.upgrade(), native.upgrade()) {
                position(&plane, &native);
            }
        });
        Ok(plane)
    }

    /// Applies mpv's pending subsurface requests on the embed parent (#771).
    /// GTK thread only, like [`okp_wayland_video_position`].
    pub(crate) fn commit_embed_parent(&self) {
        if self.alive.load(Ordering::Acquire) {
            unsafe { okp_wayland_video_commit_parent(self.pointer.as_ptr()) };
        }
    }

    pub(crate) fn make_current(&self) -> bool {
        self.alive.load(Ordering::Acquire)
            && unsafe { okp_wayland_video_plane_make_current(self.pointer.as_ptr()) }
    }

    pub(crate) fn release_current(&self) -> bool {
        unsafe { okp_wayland_video_plane_release_current(self.pointer.as_ptr()) }
    }

    pub(crate) fn swap(&self) -> bool {
        self.alive.load(Ordering::Acquire)
            && unsafe { okp_wayland_video_plane_swap(self.pointer.as_ptr()) }
    }

    pub(crate) fn take_presentation_feedback(&self) -> Vec<okp_mpv::WaylandPresentationFeedback> {
        let mut feedback = Vec::new();
        loop {
            let mut record = NativeFeedbackRecord::default();
            if !unsafe { okp_wayland_video_plane_take_feedback(self.pointer.as_ptr(), &mut record) }
            {
                break;
            }
            match record.kind {
                1 => feedback.push(okp_mpv::WaylandPresentationFeedback::Presented {
                    observed_monotonic_ns: record.observed_monotonic_ns,
                    presented_ns: record.presented_ns,
                    refresh_ns: record.refresh_ns,
                    sequence: record.sequence,
                    flags: record.flags,
                    width: record.width,
                    height: record.height,
                }),
                2 => feedback.push(okp_mpv::WaylandPresentationFeedback::Discarded {
                    observed_monotonic_ns: record.observed_monotonic_ns,
                }),
                _ => {}
            }
        }
        feedback
    }

    pub(crate) fn resize(&self, width: i32, height: i32, scale: f64) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        let width = width.max(1);
        let height = height.max(1);
        let render_size = native_render_size(width, height, scale);
        self.width.store(width, Ordering::Release);
        self.height.store(height, Ordering::Release);
        self.buffer_width
            .store(render_size.width, Ordering::Release);
        self.buffer_height
            .store(render_size.height, Ordering::Release);
    }

    pub(crate) fn geometry_snapshot(&self) -> NativeVideoGeometrySnapshot {
        NativeVideoGeometrySnapshot {
            requested_width: self.width.load(Ordering::Acquire),
            requested_height: self.height.load(Ordering::Acquire),
            requested_buffer_width: self.buffer_width.load(Ordering::Acquire),
            requested_buffer_height: self.buffer_height.load(Ordering::Acquire),
            applied_width: self.applied_width.load(Ordering::Acquire),
            applied_height: self.applied_height.load(Ordering::Acquire),
            applied_buffer_width: self.applied_buffer_width.load(Ordering::Acquire),
            applied_buffer_height: self.applied_buffer_height.load(Ordering::Acquire),
        }
    }

    pub(crate) fn prepare_frame(&self) -> Option<okp_mpv::RenderTargetSize> {
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        let width = self.width.load(Ordering::Acquire);
        let height = self.height.load(Ordering::Acquire);
        let buffer_width = self.buffer_width.load(Ordering::Acquire);
        let buffer_height = self.buffer_height.load(Ordering::Acquire);
        let changed = self.applied_width.swap(width, Ordering::AcqRel) != width
            || self.applied_height.swap(height, Ordering::AcqRel) != height
            || self
                .applied_buffer_width
                .swap(buffer_width, Ordering::AcqRel)
                != buffer_width
            || self
                .applied_buffer_height
                .swap(buffer_height, Ordering::AcqRel)
                != buffer_height;
        if changed {
            unsafe {
                okp_wayland_video_plane_resize(
                    self.pointer.as_ptr(),
                    width,
                    height,
                    buffer_width,
                    buffer_height,
                );
            }
        }
        Some(okp_mpv::RenderTargetSize {
            width: buffer_width,
            height: buffer_height,
        })
    }

    /// Corner radius of the rounded shell above the plane, logical px.
    /// Zero restores the square plane. The value only touches an atomic on
    /// the C side; the render thread applies it on its next present, so this
    /// is safe to call from the GTK thread (follow with a forced render).
    pub(crate) fn set_corner_radius(&self, logical_radius: i32) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        unsafe {
            okp_wayland_video_plane_set_corner_radius(self.pointer.as_ptr(), logical_radius.max(0));
        }
    }

    pub(crate) fn disable(&self) {
        self.alive.store(false, Ordering::Release);
    }
}

pub(crate) fn wayland_dmabuf_target(
    widget: &impl IsA<gtk::Widget>,
    plane: &Arc<NativeVideoPlane>,
) -> Result<okp_mpv::WaylandDmabufTarget, String> {
    use gtk::glib::translate::ToGlibPtr;

    let display = widget.display();
    if !is_wayland_display(display.type_().name()) {
        return Err("the active GDK display is not Wayland".to_owned());
    }
    let surface = widget
        .native()
        .and_then(|native| native.surface())
        .ok_or_else(|| "the GTK window has no realized GDK surface".to_owned())?;
    let get_wl_display = resolve_display_symbol(c"gdk_wayland_display_get_wl_display")?;
    let display_pointer = NonNull::new(unsafe { get_wl_display(display.to_glib_none().0) })
        .ok_or_else(|| "GDK returned a null wl_display".to_owned())?;
    // SAFETY: keep both the GDK toplevel and its video parent alive for mpv.
    let parent = NonNull::new(unsafe { okp_wayland_video_parent(plane.pointer.as_ptr()) })
        .ok_or_else(|| "missing Wayland video parent".to_owned())?;
    Ok(unsafe {
        okp_mpv::WaylandDmabufTarget::new(
            display_pointer,
            parent,
            (display, surface, Arc::clone(plane)),
        )
    })
}

pub(crate) fn wayland_scale_units(widget: &impl IsA<gtk::Widget>) -> i32 {
    wayland_scale_units_for(native_surface_scale(widget))
}

pub(crate) fn wayland_scale_units_for(scale: f64) -> i32 {
    (normalized_surface_scale(scale) * 120.0)
        .round()
        .clamp(1.0, f64::from(i32::MAX)) as i32
}

pub(crate) fn native_surface_scale(widget: &impl IsA<gtk::Widget>) -> f64 {
    widget
        .native()
        .and_then(|native| native.surface())
        .map(|surface| {
            // GTK 4.14+ exposes the compositor's fractional surface scale.
            // Discover it dynamically to preserve the GTK 4.10 runtime floor.
            let scale = if surface.find_property("scale").is_some() {
                surface.property::<f64>("scale")
            } else {
                f64::from(surface.scale_factor())
            };
            normalized_surface_scale(scale)
        })
        .unwrap_or_else(|| normalized_surface_scale(f64::from(widget.scale_factor())))
}

fn normalized_surface_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

pub(crate) fn native_render_size(width: i32, height: i32, scale: f64) -> okp_mpv::RenderTargetSize {
    let scale = normalized_surface_scale(scale);
    okp_mpv::RenderTargetSize {
        width: (f64::from(width.max(1)) * scale).round() as i32,
        height: (f64::from(height.max(1)) * scale).round() as i32,
    }
}

impl Drop for NativeVideoPlane {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        unsafe {
            okp_wayland_video_plane_destroy(self.pointer.as_ptr());
        }
    }
}

fn resolve_display_symbol(name: &CStr) -> Result<GetDisplayHandle, String> {
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if symbol.is_null() {
        return Err(format!("{} is unavailable", name.to_string_lossy()));
    }
    Ok(unsafe { std::mem::transmute::<*mut c_void, GetDisplayHandle>(symbol) })
}

fn resolve_surface_symbol(name: &CStr) -> Result<GetSurfaceHandle, String> {
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if symbol.is_null() {
        return Err(format!("{} is unavailable", name.to_string_lossy()));
    }
    Ok(unsafe { std::mem::transmute::<*mut c_void, GetSurfaceHandle>(symbol) })
}

fn c_error(buffer: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_render_size_applies_the_wayland_buffer_scale() {
        let plane = NativeVideoPlane {
            pointer: NonNull::dangling(),
            width: AtomicI32::new(1280),
            height: AtomicI32::new(691),
            buffer_width: AtomicI32::new(1920),
            buffer_height: AtomicI32::new(1037),
            applied_width: AtomicI32::new(1280),
            applied_height: AtomicI32::new(691),
            applied_buffer_width: AtomicI32::new(1920),
            applied_buffer_height: AtomicI32::new(1037),
            alive: AtomicBool::new(true),
        };
        assert_eq!(
            plane.prepare_frame(),
            Some(okp_mpv::RenderTargetSize {
                width: 1920,
                height: 1037
            })
        );
        std::mem::forget(plane);
    }

    #[test]
    fn native_render_size_preserves_fractional_surface_scale() {
        assert_eq!(
            native_render_size(1280, 691, 1.5),
            okp_mpv::RenderTargetSize {
                width: 1920,
                height: 1037,
            }
        );
        assert_eq!(
            native_render_size(1280, 691, f64::NAN),
            okp_mpv::RenderTargetSize {
                width: 1280,
                height: 691,
            }
        );
    }
}

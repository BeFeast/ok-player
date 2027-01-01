//! Demand-driven redraws for the GtkGLArea and software (cairo) video areas.
//!
//! The GTK video paths used to queue a render from a fixed 16 ms timer whether or
//! not libmpv had anything new to show. On software GL that kept the main thread
//! and the GL rasterizer busy even with nothing loaded (#1277). A redraw is now
//! requested only when libmpv's render update callback fires (a new or changed
//! frame), when the shell crosses a playback edge libmpv does not announce
//! (media closed, pause toggled), or when a capture needs a fresh frame. GTK
//! itself re-renders both widgets when their allocation changes.

use std::os::raw::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::glib;
use gtk::prelude::*;

/// Collapses any number of redraw requests into one main-thread dispatch.
///
/// libmpv may call its update callback many times between two main-loop
/// iterations; only the first request after a dispatch schedules work.
#[derive(Debug)]
pub(crate) struct RedrawCoalescer {
    pending: AtomicBool,
    alive: AtomicBool,
}

impl Default for RedrawCoalescer {
    fn default() -> Self {
        Self {
            pending: AtomicBool::new(false),
            alive: AtomicBool::new(true),
        }
    }
}

impl RedrawCoalescer {
    /// Records a request. Returns `true` when the caller must schedule a
    /// dispatch, i.e. no dispatch is already outstanding.
    pub(crate) fn request(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.pending.swap(true, Ordering::AcqRel)
    }

    /// Consumes the outstanding request on the main thread. Returns `true` when
    /// the widget should be redrawn.
    pub(crate) fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel) && self.alive.load(Ordering::Acquire)
    }

    pub(crate) fn disable(&self) {
        self.alive.store(false, Ordering::Release);
        self.pending.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoRedrawTarget {
    /// `GtkGLArea` with auto-render off: `queue_render()`.
    GlArea,
    /// `GtkDrawingArea` drawing libmpv's software frame: `queue_draw()`.
    DrawingArea,
}

struct Shared {
    coalescer: RedrawCoalescer,
    widget: glib::SendWeakRef<gtk::Widget>,
    target: VideoRedrawTarget,
}

impl Shared {
    fn queue_on_main_thread(&self) {
        if let Some(widget) = self.widget.upgrade() {
            match self.target {
                VideoRedrawTarget::GlArea => match widget.downcast_ref::<gtk::GLArea>() {
                    Some(area) => area.queue_render(),
                    None => widget.queue_draw(),
                },
                VideoRedrawTarget::DrawingArea => widget.queue_draw(),
            }
        }
    }
}

/// Cross-thread redraw request for one realized video area.
///
/// Cloning is cheap. The handle may be poked from libmpv's internal threads; the
/// widget is only touched on the GTK main thread that created it.
#[derive(Clone)]
pub(crate) struct VideoRedrawSignal {
    shared: Arc<Shared>,
}

impl VideoRedrawSignal {
    pub(crate) fn new(widget: &impl IsA<gtk::Widget>, target: VideoRedrawTarget) -> Self {
        let widget: gtk::Widget = widget.as_ref().clone();
        Self {
            shared: Arc::new(Shared {
                coalescer: RedrawCoalescer::default(),
                widget: widget.downgrade().into(),
                target,
            }),
        }
    }

    /// Requests one redraw of the video area. Safe from any thread.
    pub(crate) fn request(&self) {
        request_shared(&self.shared);
    }

    /// Queue a fresh render before GTK composites a newly revealed video area.
    pub(crate) fn queue_on_main_thread(&self) {
        self.shared.queue_on_main_thread();
    }

    /// Stops all further redraws; called when the render context goes away.
    pub(crate) fn disable(&self) {
        self.shared.coalescer.disable();
    }

    /// Hands libmpv a context pointer for [`video_redraw_trampoline`].
    ///
    /// The pointer owns one strong reference that is never released: libmpv's
    /// engine may outlive the widget (a closing window hands it to a bounded
    /// teardown), and a late callback must not reach freed memory. That costs
    /// one small allocation per realized video area; [`Self::disable`] makes the
    /// leaked handle inert.
    pub(crate) fn leak_callback_context(&self) -> *mut c_void {
        Arc::into_raw(Arc::clone(&self.shared)) as *mut c_void
    }
}

fn request_shared(shared: &Arc<Shared>) {
    if !shared.coalescer.request() {
        return;
    }
    let shared = Arc::clone(shared);
    // DEFAULT priority matches the timer this replaces, so a redraw is never
    // starved behind GTK's own idle work during playback.
    glib::idle_add_full(glib::Priority::DEFAULT, move || {
        if shared.coalescer.take() {
            shared.queue_on_main_thread();
        }
        glib::ControlFlow::Break
    });
}

/// libmpv render update callback (`mpv_render_context_set_update_callback`).
///
/// # Safety
///
/// `ctx` must come from [`VideoRedrawSignal::leak_callback_context`]. The callback
/// only schedules main-thread work; it never calls libmpv.
pub(crate) unsafe extern "C" fn video_redraw_trampoline(ctx: *mut c_void) {
    let ctx = ctx as *const Shared;
    if ctx.is_null() {
        return;
    }
    // SAFETY: the leaked strong reference keeps `Shared` alive forever; take a
    // temporary extra reference so the idle closure can own one.
    let shared = unsafe {
        Arc::increment_strong_count(ctx);
        Arc::from_raw(ctx)
    };
    request_shared(&shared);
}

/// Playback edges that change what the video area shows without libmpv calling
/// its update callback: closing media tears the VO down silently, so the last
/// frame would otherwise stay on screen until something else repainted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VideoRedrawEdges {
    last: Option<(bool, bool)>,
}

impl VideoRedrawEdges {
    /// Returns `true` when `(has_media, paused)` differs from the previous poll.
    pub(crate) fn observe(&mut self, has_media: bool, paused: bool) -> bool {
        let next = (has_media, paused && has_media);
        self.last
            .replace(next)
            .is_some_and(|previous| previous != next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_coalescer_schedules_nothing() {
        let coalescer = RedrawCoalescer::default();
        // No requests: the main thread finds nothing to redraw, however often it looks.
        for _ in 0..1000 {
            assert!(!coalescer.take());
        }
    }

    #[test]
    fn a_burst_of_update_callbacks_schedules_one_redraw() {
        let coalescer = RedrawCoalescer::default();
        assert!(coalescer.request());
        for _ in 0..50 {
            assert!(
                !coalescer.request(),
                "an outstanding dispatch absorbs repeats"
            );
        }
        assert!(coalescer.take());
        assert!(!coalescer.take(), "one dispatch, one redraw");
        assert!(coalescer.request(), "the next frame schedules again");
        assert!(coalescer.take());
    }

    #[test]
    fn a_disabled_coalescer_ignores_late_callbacks() {
        let coalescer = RedrawCoalescer::default();
        assert!(coalescer.request());
        coalescer.disable();
        assert!(
            !coalescer.take(),
            "a request queued before teardown is dropped"
        );
        assert!(!coalescer.request());
        assert!(!coalescer.take());
    }

    #[test]
    fn requests_from_other_threads_coalesce() {
        let coalescer = Arc::new(RedrawCoalescer::default());
        let scheduled: usize = (0..8)
            .map(|_| {
                let coalescer = Arc::clone(&coalescer);
                std::thread::spawn(move || (0..100).filter(|_| coalescer.request()).count())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|join| join.join().expect("request thread"))
            .sum();
        assert_eq!(scheduled, 1);
        assert!(coalescer.take());
    }

    #[test]
    fn steady_idle_and_steady_playback_raise_no_edge() {
        let mut edges = VideoRedrawEdges::default();
        assert!(!edges.observe(false, false), "the first poll only records");
        for _ in 0..100 {
            assert!(!edges.observe(false, false));
        }
        assert!(edges.observe(true, false), "media loaded");
        for _ in 0..100 {
            assert!(!edges.observe(true, false));
        }
    }

    #[test]
    fn close_media_and_pause_toggles_raise_an_edge() {
        let mut edges = VideoRedrawEdges::default();
        edges.observe(true, false);
        assert!(edges.observe(true, true), "pause");
        assert!(edges.observe(true, false), "resume");
        assert!(edges.observe(false, false), "close media clears the frame");
        assert!(
            !edges.observe(false, true),
            "a paused flag without media is not an edge"
        );
    }
}

//! Who owns the toplevel size during interactive resizes on Wayland (#1166).
//!
//! On Wayland an ordinary edge drag is handed to the compositor (`xdg_toplevel.resize`), so it
//! can keep the opposite corner stationary. A Shift-locked drag stays client-sized: the app
//! resolves the aspect-locked size itself and requests it. The two paths interact badly on
//! Mutter: when a compositor resize ends, the last `xdg_toplevel.configure` still carries the
//! `resizing` state (Mutter emits it from `grab_op_ended` while the drag is still current).
//! GDK treats a `resizing` configure as a fixed size and keeps applying it to every later
//! layout until the compositor sends another configure, so a client size request made after
//! a compositor resize is silently replaced by the stale configured size. The window only
//! catches up when something unrelated, such as a focus change, makes Mutter reconfigure it.
//!
//! The one lever a GTK client has is its size hints: GDK constrains the configured size by
//! them, and a non-resizable toplevel advertises `min == max == requested size`. Pinning the
//! toplevel for the client-sized drag makes GDK honour each requested size. Releasing the
//! pin while GDK still holds the stale configure would snap the window back to it, so the
//! pin is kept after the drag until the compositor reconfigures the window (any toplevel
//! state change: focus, maximize, fullscreen, tiling). Each pinned commit updates the
//! compositor's idea of the window size, so that next configure carries the pinned size and
//! releasing then cannot snap.
//!
//! While the pin is held the compositor refuses its own resize grab (a fixed-size window is
//! not resizable to Mutter), so ordinary drags are resolved client-side as well: the
//! top-left origin stays put, as for every client-sized drag on Wayland. App-initiated
//! maximize and fullscreen still work and end the hold through their state change. Shift
//! pressed during a drag the compositor already owns has no effect: the compositor holds the
//! pointer and no events reach the app until release, so that drag finishes unlocked.
//!
//! This module is the decision logic only; the GTK shell reports observations and applies
//! the returned routes and pin actions.

/// How the shell should run a drag that is starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragRoute {
    /// Hand the press to the compositor (`gdk::Toplevel::begin_resize`).
    Compositor,
    /// Resolve the size in the app. With `pin`, the toplevel must be non-resizable at its
    /// current size before the first request.
    Client { pin: bool },
}

/// What the shell should do with the toplevel's resizable flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinAction {
    /// Nothing changes.
    Keep,
    /// Make the toplevel resizable again.
    Release,
}

/// Tracks whether GDK may be holding a compositor-configured size and whether the app pins
/// the toplevel. One instance per toplevel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResizeAuthority {
    /// GDK may still apply a `resizing` configure from the compositor.
    compositor_size_sticky: bool,
    /// The toplevel is non-resizable at the size the app requested.
    pinned: bool,
    /// A client-sized drag is in progress.
    client_drag: bool,
    /// A compositor grab was started and the app has not seen pointer input since, so the
    /// grab may still be running and its sticky final configure may still be to come.
    compositor_grab_open: bool,
}

impl ResizeAuthority {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub fn compositor_size_sticky(&self) -> bool {
        self.compositor_size_sticky
    }

    /// A drag starts on a resize grip. `shift` is the modifier state at press;
    /// `compositor_resize` is whether this display can hand edge drags to the compositor
    /// (Wayland). X11 always resizes client-side and never needs a pin.
    pub fn begin_drag(&mut self, shift: bool, compositor_resize: bool) -> DragRoute {
        if !compositor_resize {
            self.client_drag = true;
            return DragRoute::Client { pin: false };
        }
        if !shift && !self.pinned {
            // The compositor's final configure for this grab will be sticky in GDK.
            self.compositor_size_sticky = true;
            self.compositor_grab_open = true;
            self.client_drag = false;
            return DragRoute::Compositor;
        }
        // Shift drags, and every drag while a pin is held, are client-sized. Pin whenever a
        // stale compositor size could override the request.
        let pin = self.pinned || self.compositor_size_sticky;
        self.pinned = pin;
        self.compositor_grab_open = false;
        self.client_drag = true;
        DragRoute::Client { pin }
    }

    /// The drag ended (release, cancel, or a superseding state change).
    pub fn end_drag(&mut self) -> PinAction {
        self.client_drag = false;
        self.release_if_safe()
    }

    /// The toplevel's state changed (focus, maximize, fullscreen, tiling, ...). On Wayland a
    /// state change arrives in a fresh configure, which replaces any stale `resizing` one.
    pub fn configure_refreshed(&mut self) -> PinAction {
        // A state change during a compositor grab (the press focusing the window, say) is
        // followed by the grab's own sticky final configure, so it proves nothing.
        if !self.compositor_grab_open {
            self.compositor_size_sticky = false;
        }
        self.release_if_safe()
    }

    /// The app received pointer input. The compositor holds the pointer for the whole of a
    /// grab, so any compositor resize has ended by now.
    pub fn pointer_seen(&mut self) {
        self.compositor_grab_open = false;
    }

    /// The compositor changed the window size without a drag the app started (for example
    /// a Super+drag or keyboard resize). Its last configure may be sticky in GDK.
    pub fn compositor_resized(&mut self) {
        if !self.client_drag && !self.pinned {
            self.compositor_size_sticky = true;
        }
    }

    fn release_if_safe(&mut self) -> PinAction {
        if self.pinned && !self.client_drag && !self.compositor_size_sticky {
            self.pinned = false;
            PinAction::Release
        } else {
            PinAction::Keep
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Size = (i32, i32);

    /// Model of the GDK Wayland toplevel sizing rules (GTK 4.14 through 4.22,
    /// `gdk_wayland_toplevel_handle_configure` and `_compute_size`), plus the Mutter
    /// behaviour that matters here: a client commit updates the size Mutter reports in its
    /// next configure, a fixed-size toplevel cannot start a compositor grab, and the
    /// configure that ends a grab still says `resizing`.
    struct Session {
        /// Size requested through `gtk_window_set_default_size`.
        default_size: Size,
        resizable: bool,
        /// GDK's stored configure: size, `size_is_fixed`.
        configured: Option<(Size, bool)>,
        /// Last committed window geometry.
        committed: Size,
        /// What Mutter will send in its next state-change configure.
        compositor_last_sent: Size,
        focused: bool,
    }

    impl Session {
        fn new(size: Size) -> Self {
            Self {
                default_size: size,
                resizable: true,
                configured: None,
                committed: size,
                compositor_last_sent: size,
                focused: true,
            }
        }

        /// One GDK layout pass followed by a commit.
        fn layout(&mut self) {
            let hint = (!self.resizable).then_some(self.default_size);
            let size = match self.configured {
                Some((configured, fixed)) => {
                    if !fixed {
                        self.configured = None;
                    }
                    // `should_constrain` holds for every non-0x0 configure.
                    hint.unwrap_or(configured)
                }
                None => self.default_size,
            };
            self.committed = size;
            self.compositor_last_sent = size;
        }

        fn configure(&mut self, size: Size, resizing: bool) {
            self.configured = Some((size, resizing));
            self.layout();
        }

        /// A compositor-owned drag from `start` to `end`: begin configure, motion, and the
        /// final configure that still carries `resizing`. Returns false when Mutter refuses
        /// the grab because the toplevel is fixed-size.
        fn compositor_drag(&mut self, end: Size) -> bool {
            if !self.resizable {
                return false;
            }
            let start = self.compositor_last_sent;
            self.configure(start, true);
            self.configure(end, true);
            self.configure(end, true);
            true
        }

        fn request(&mut self, size: Size) {
            self.default_size = size;
            self.layout();
        }

        fn set_resizable(&mut self, resizable: bool) {
            if !resizable {
                self.default_size = self.committed;
            }
            self.resizable = resizable;
            self.layout();
        }

        fn focus_change(&mut self) {
            self.focused = !self.focused;
            let size = self.compositor_last_sent;
            self.configure(size, false);
        }
    }

    /// Shell glue: what `okp-linux-gtk` does with the authority's answers.
    struct Shell {
        authority: ResizeAuthority,
        session: Session,
        use_authority: bool,
    }

    impl Shell {
        fn new(use_authority: bool) -> Self {
            Self {
                authority: ResizeAuthority::new(),
                session: Session::new((1120, 680)),
                use_authority,
            }
        }

        fn apply(&mut self, action: PinAction) {
            if action == PinAction::Release {
                self.session.set_resizable(true);
            }
        }

        fn ordinary_drag(&mut self, end: Size) {
            self.authority.pointer_seen();
            match self.authority.begin_drag(false, true) {
                DragRoute::Compositor => {
                    assert!(
                        self.session.compositor_drag(end),
                        "compositor refused the grab"
                    );
                }
                DragRoute::Client { pin } => self.client_drag(pin, end),
            }
            let action = self.authority.end_drag();
            self.apply(action);
        }

        fn shift_drag(&mut self, steps: &[Size]) {
            self.authority.pointer_seen();
            let route = if self.use_authority {
                self.authority.begin_drag(true, true)
            } else {
                DragRoute::Client { pin: false }
            };
            let DragRoute::Client { pin } = route else {
                panic!("a Shift drag must be client-sized");
            };
            for &size in steps {
                self.client_drag(pin, size);
            }
            let action = self.authority.end_drag();
            self.apply(action);
        }

        fn client_drag(&mut self, pin: bool, size: Size) {
            if pin && self.session.resizable {
                self.session.set_resizable(false);
            }
            self.session.request(size);
        }

        fn focus_change(&mut self) {
            self.authority.pointer_seen();
            self.session.focus_change();
            let action = self.authority.configure_refreshed();
            self.apply(action);
        }

        fn size(&self) -> Size {
            self.session.committed
        }
    }

    #[test]
    fn negative_control_shift_drag_stalls_after_compositor_resize_without_pin() {
        let mut shell = Shell::new(false);
        shell.ordinary_drag((1216, 762));
        assert_eq!(shell.size(), (1216, 762));

        shell.shift_drag(&[(1180, 740), (1144, 717)]);

        assert_eq!(
            shell.size(),
            (1216, 762),
            "the model must reproduce the stall: GDK keeps the sticky resizing configure"
        );
        // A focus change is what unstuck the window in the field report.
        shell.focus_change();
        shell.session.request((1144, 717));
        assert_eq!(shell.size(), (1144, 717));
    }

    #[test]
    fn negative_control_releasing_the_pin_at_release_snaps_back() {
        let mut session = Session::new((1120, 680));
        assert!(session.compositor_drag((1216, 762)));
        session.set_resizable(false);
        session.request((1144, 717));
        assert_eq!(session.committed, (1144, 717));

        session.set_resizable(true);

        assert_eq!(
            session.committed,
            (1216, 762),
            "unpinning while stale snaps back"
        );
    }

    #[test]
    fn shift_drag_follows_the_pointer_after_a_compositor_resize() {
        let mut shell = Shell::new(true);
        shell.ordinary_drag((1216, 762));

        shell.shift_drag(&[(1180, 740), (1144, 717)]);

        assert_eq!(shell.size(), (1144, 717));
        assert!(
            shell.authority.is_pinned(),
            "pin is held until a fresh configure"
        );
        assert!(shell.session.focused, "no focus change is needed");
    }

    #[test]
    fn ordinary_shift_ordinary_without_refocus_shrinking_and_expanding() {
        let mut shell = Shell::new(true);

        shell.ordinary_drag((1216, 762));
        assert_eq!(shell.size(), (1216, 762));

        shell.shift_drag(&[(1144, 717)]);
        assert_eq!(shell.size(), (1144, 717));

        // The held pin makes this ordinary drag client-sized; it must not snap back.
        shell.ordinary_drag((1100, 700));
        assert_eq!(shell.size(), (1100, 700));

        shell.shift_drag(&[(1200, 732), (1260, 769)]);
        assert_eq!(shell.size(), (1260, 769));

        shell.ordinary_drag((1300, 800));
        assert_eq!(shell.size(), (1300, 800));
        assert!(shell.session.focused);
    }

    #[test]
    fn a_fresh_configure_releases_the_pin_without_snapping() {
        let mut shell = Shell::new(true);
        shell.ordinary_drag((1216, 762));
        shell.shift_drag(&[(1144, 717)]);
        assert!(shell.authority.is_pinned());

        shell.focus_change();

        assert!(!shell.authority.is_pinned());
        assert!(shell.session.resizable);
        assert_eq!(shell.size(), (1144, 717));

        // Ordinary drags go back to the compositor and still start from the pinned size.
        shell.ordinary_drag((1180, 740));
        assert_eq!(shell.size(), (1180, 740));
    }

    #[test]
    fn shift_drag_without_a_prior_compositor_resize_needs_no_pin() {
        let mut shell = Shell::new(true);

        shell.shift_drag(&[(1048, 636)]);

        assert_eq!(shell.size(), (1048, 636));
        assert!(!shell.authority.is_pinned());
        assert!(shell.session.resizable);

        shell.ordinary_drag((1216, 762));
        assert_eq!(shell.size(), (1216, 762));
    }

    #[test]
    fn issue_sequence_fresh_shift_then_ordinary_then_shift() {
        let mut shell = Shell::new(true);
        shell.shift_drag(&[(1048, 636)]);
        assert_eq!(shell.size(), (1048, 636));

        shell.ordinary_drag((1216, 762));
        shell.shift_drag(&[(1144, 717)]);

        assert_eq!(shell.size(), (1144, 717));
    }

    #[test]
    fn x11_never_routes_to_the_compositor_or_pins() {
        let mut authority = ResizeAuthority::new();
        assert_eq!(
            authority.begin_drag(false, false),
            DragRoute::Client { pin: false }
        );
        assert_eq!(authority.end_drag(), PinAction::Keep);
        assert_eq!(
            authority.begin_drag(true, false),
            DragRoute::Client { pin: false }
        );
        assert_eq!(authority.end_drag(), PinAction::Keep);
        assert!(!authority.is_pinned());
    }

    #[test]
    fn a_state_change_during_a_pinned_drag_waits_for_release() {
        let mut authority = ResizeAuthority::new();
        assert_eq!(authority.begin_drag(false, true), DragRoute::Compositor);
        authority.end_drag();
        assert_eq!(
            authority.begin_drag(true, true),
            DragRoute::Client { pin: true }
        );

        assert_eq!(authority.configure_refreshed(), PinAction::Keep);
        assert!(authority.is_pinned());

        assert_eq!(authority.end_drag(), PinAction::Release);
        assert!(!authority.is_pinned());
    }

    #[test]
    fn a_focus_change_inside_a_compositor_grab_does_not_clear_the_sticky_size() {
        let mut authority = ResizeAuthority::new();
        assert_eq!(authority.begin_drag(false, true), DragRoute::Compositor);
        authority.end_drag();

        // The press focused the window while the compositor was resizing it.
        authority.configure_refreshed();
        assert!(authority.compositor_size_sticky());

        // After the grab the app sees the pointer again; only now can a refresh count.
        authority.pointer_seen();
        assert_eq!(
            authority.begin_drag(true, true),
            DragRoute::Client { pin: true }
        );
        assert_eq!(authority.end_drag(), PinAction::Keep);
        authority.pointer_seen();
        assert_eq!(authority.configure_refreshed(), PinAction::Release);
    }

    #[test]
    fn a_foreign_compositor_resize_makes_the_next_shift_drag_pin() {
        let mut authority = ResizeAuthority::new();
        authority.compositor_resized();
        assert!(authority.compositor_size_sticky());
        assert_eq!(
            authority.begin_drag(true, true),
            DragRoute::Client { pin: true }
        );
    }

    #[test]
    fn size_changes_from_the_apps_own_drag_are_not_foreign() {
        let mut authority = ResizeAuthority::new();
        assert_eq!(
            authority.begin_drag(true, true),
            DragRoute::Client { pin: false }
        );
        authority.compositor_resized();
        assert_eq!(authority.end_drag(), PinAction::Keep);
        assert!(!authority.compositor_size_sticky());
    }

    #[test]
    fn maximize_while_pinned_releases_through_its_state_change() {
        let mut authority = ResizeAuthority::new();
        authority.begin_drag(false, true);
        authority.end_drag();
        authority.begin_drag(true, true);
        assert_eq!(authority.end_drag(), PinAction::Keep);

        assert_eq!(authority.configure_refreshed(), PinAction::Release);
        assert_eq!(authority.begin_drag(false, true), DragRoute::Compositor);
    }
}

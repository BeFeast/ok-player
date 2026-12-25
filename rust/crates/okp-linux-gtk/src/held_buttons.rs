//! Keeps a click alive when GTK looks at the mouse button too early (#1611).
//!
//! After a layout GTK makes up a motion event, to find out what is under the pointer now. On X11
//! it asks the server for the buttons at that moment, so the answer can already say "released"
//! while the release itself still waits in the queue. A gesture takes a motion without its button
//! for a lost release and resets: the press is dropped and the click does nothing.
//!
//! The made-up event has no time stamp. A real motion has one, and it still ends a press whose
//! release never came, for example after the window manager took over a move.

use super::*;

/// The mouse buttons whose press this window has seen and whose release it has not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HeldButtons(gdk::ModifierType);

impl HeldButtons {
    const NONE: Self = Self(gdk::ModifierType::empty());

    fn mask(button: u32) -> gdk::ModifierType {
        match button {
            1 => gdk::ModifierType::BUTTON1_MASK,
            2 => gdk::ModifierType::BUTTON2_MASK,
            3 => gdk::ModifierType::BUTTON3_MASK,
            4 => gdk::ModifierType::BUTTON4_MASK,
            5 => gdk::ModifierType::BUTTON5_MASK,
            _ => gdk::ModifierType::empty(),
        }
    }

    fn press(&mut self, button: u32) {
        self.0 |= Self::mask(button);
    }

    fn release(&mut self, button: u32) {
        self.0 &= !Self::mask(button);
    }

    /// Whether this motion runs ahead of a release that is still to come.
    fn motion_is_early(&mut self, time: u32, buttons: gdk::ModifierType) -> bool {
        if time == gdk::CURRENT_TIME {
            return !buttons.contains(self.0);
        }
        self.0 &= buttons;
        false
    }
}

/// Keep the made-up motion events that run ahead of a release from every gesture in `window`.
/// Call it after the other controllers of the window are added: GTK asks the newest one first.
pub(crate) fn keep_presses_until_release(window: &impl IsA<gtk::Widget>) {
    let held = Cell::new(HeldButtons::NONE);
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    events.connect_event(move |_, event| {
        let mut buttons = held.get();
        let mut early = false;
        if let Some(button) = event.downcast_ref::<gdk::ButtonEvent>() {
            if event.event_type() == gdk::EventType::ButtonPress {
                buttons.press(button.button());
            } else {
                buttons.release(button.button());
            }
        } else if event.event_type() == gdk::EventType::MotionNotify {
            early = buttons.motion_is_early(event.time(), event.modifier_state());
        } else if event.event_type() == gdk::EventType::GrabBroken {
            buttons = HeldButtons::NONE;
        }
        held.set(buttons);
        if early {
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!("interaction: motion-ahead-of-release-held");
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(events);
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: gdk::ModifierType = gdk::ModifierType::BUTTON1_MASK;
    const NONE: gdk::ModifierType = gdk::ModifierType::empty();

    #[test]
    fn only_a_made_up_motion_before_the_release_is_early() {
        let mut held = HeldButtons::NONE;
        assert!(!held.motion_is_early(0, NONE), "nothing is pressed");
        held.press(1);
        assert!(!held.motion_is_early(0, LEFT), "the button is still down");
        assert!(held.motion_is_early(0, NONE));
        assert!(held.motion_is_early(0, NONE), "the next frame asks again");
        held.release(1);
        assert!(!held.motion_is_early(0, NONE));
    }

    #[test]
    fn a_real_motion_ends_a_press_whose_release_never_came() {
        let mut held = HeldButtons::NONE;
        held.press(1);
        assert!(!held.motion_is_early(1234, NONE));
        assert!(!held.motion_is_early(0, NONE));
    }

    fn xdotool(arguments: &[&str]) {
        let status = Command::new("xdotool").args(arguments).status();
        assert!(status.expect("xdotool runs").success());
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            crate::tests::settle_main_loop(1);
        }
    }

    /// Click `target` twice. Each time the button goes up on the X server while the window
    /// handles the press, and the next frame comes before the window reads the release.
    fn click_twice_with_a_frame_before_the_release(target: &gtk::Widget) {
        let window = gtk::Window::new();
        window.set_default_size(800, 600);
        window.settings().set_gtk_double_click_time(10_000);
        window.set_child(Some(target));
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pressed = Rc::new(Cell::new(0));
        let seen = Rc::clone(&pressed);
        press.connect_pressed(move |gesture, _, _, _| {
            seen.set(seen.get() + 1);
            xdotool(&["mouseup", "1"]);
            let clock = gesture.widget().and_then(|widget| widget.frame_clock());
            let clock = clock.expect("the window is on screen");
            // Ahead of the queue, where the release waits now.
            glib::idle_add_local_full(glib::Priority::HIGH, move || {
                clock.emit_by_name::<()>("flush-events", &[]);
                // Only this frame is made up, so nothing else ends its pause of the events.
                clock.emit_by_name::<()>("resume-events", &[]);
                glib::ControlFlow::Break
            });
        });
        window.add_controller(press);
        keep_presses_until_release(&window);
        // Something in the window changes its size in every frame, like a toast on its way out.
        target.add_tick_callback(|target, _| {
            target.queue_resize();
            glib::ControlFlow::Continue
        });
        window.present();
        wait_until("the window is on screen", || target.width() > 0);
        crate::tests::settle_main_loop(20);
        let over_target = || {
            let pointer = target.display().default_seat().and_then(|s| s.pointer());
            let surface = target.native().and_then(|native| native.surface());
            surface
                .zip(pointer)
                .and_then(|(surface, pointer)| surface.device_position(&pointer))
                .is_some_and(|(x, y, _)| (60.0..740.0).contains(&x) && (100.0..540.0).contains(&y))
        };
        // Without a window manager the window is in a corner or in the middle.
        for place in [["300", "200"], ["640", "500"]] {
            xdotool(&["mousemove", place[0], place[1]]);
            crate::tests::settle_main_loop(20);
            if over_target() {
                break;
            }
        }
        for count in 1..=2 {
            xdotool(&["mousedown", "1"]);
            wait_until("the press arrives", || pressed.get() == count);
            crate::tests::settle_main_loop(20);
        }
        window.destroy();
    }

    #[test]
    #[ignore = "needs an X display and xdotool; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_click_survives_a_frame_between_its_press_and_its_release() {
        crate::tests::on_gtk_thread(|| {
            let canvas = gtk::DrawingArea::new();
            let click = gtk::GestureClick::new();
            let released = Rc::new(RefCell::new(Vec::new()));
            let releases = Rc::clone(&released);
            click.connect_released(move |_, count, _, _| releases.borrow_mut().push(count));
            canvas.add_controller(click);
            click_twice_with_a_frame_before_the_release(canvas.upcast_ref());
            assert_eq!(*released.borrow(), [1, 2], "a click and its double click");
        });
    }

    #[test]
    #[ignore = "needs an X display and xdotool; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_button_works_when_a_frame_comes_before_the_release() {
        crate::tests::on_gtk_thread(|| {
            let button = gtk::Button::with_label("Play");
            let clicks = Rc::new(Cell::new(0));
            let clicked = Rc::clone(&clicks);
            button.connect_clicked(move |_| clicked.set(clicked.get() + 1));
            click_twice_with_a_frame_before_the_release(button.upcast_ref());
            assert_eq!(clicks.get(), 2);
        });
    }
}

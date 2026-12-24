//! #1565: a pointer left over the playing window must not keep the controls up.
//! GTK repeats the motion event at unchanged coordinates after layout changes.

use super::*;

fn motion_controllers(widget: &gtk::Widget) -> Vec<gtk::EventControllerMotion> {
    let controllers = widget.observe_controllers();
    (0..controllers.n_items())
        .filter_map(|index| controllers.item(index).and_downcast())
        .collect()
}

fn emit_at(widget: &gtk::Widget, signal: &str, x: f64, y: f64) {
    let controllers = motion_controllers(widget);
    assert!(!controllers.is_empty(), "nothing follows the pointer here");
    for motion in controllers {
        motion.emit_by_name::<()>(signal, &[&x, &y]);
    }
}

fn only_with_class(root: &gtk::Widget, class: &str) -> gtk::Widget {
    let found = descendants_with_class(root, class);
    assert_eq!(found.len(), 1, "one {class}");
    found[0].clone()
}

/// The production controls in a mapped window, with the overlay that hosts them.
fn controls_in_window(
    chrome: &Rc<ChromeVisibility>,
) -> (gtk::ApplicationWindow, gtk::Overlay, Controls) {
    let window = gtk::ApplicationWindow::builder()
        .application(&test_application())
        .default_width(1000)
        .default_height(240)
        .build();
    let controls = build_controls(
        &window,
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(PlayerState::default())),
        Rc::new(Cell::new(false)),
        Rc::new(Cell::new(false)),
        Rc::new(StatusToast::new()),
        Rc::clone(chrome),
    );
    let host = gtk::Overlay::new();
    host.set_child(Some(&controls_bar(&controls)));
    controls
        .volume
        .attach_readout_overlay(&host, &controls.osc_bar);
    window.set_child(Some(&host));
    window.present();
    settle_main_loop(40);
    (window, host, controls)
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn repeated_motion_at_rest_lets_the_controls_hide_and_travel_brings_them_back() {
    on_gtk_thread(|| {
        let chrome = Rc::new(ChromeVisibility::new());
        chrome.set_has_media(true);
        let overlay = gtk::Overlay::new();
        connect_chrome_activity(&overlay, Rc::clone(&chrome));
        let pointer = overlay.clone().upcast::<gtk::Widget>();

        chrome.set_auto_hide_enabled(true);
        // Longer than the 2.5 s hide delay, with a repeat well inside it.
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(3500) {
            emit_at(&pointer, "motion", 400.0, 300.0);
            settle_main_loop(10);
        }
        assert!(
            !chrome.is_revealed(),
            "a resting pointer kept the controls up"
        );

        emit_at(&pointer, "motion", 420.0, 300.0);
        assert!(chrome.is_revealed(), "a moved pointer shows the controls");
        settle_main_loop(280);
        assert!(!chrome.is_revealed(), "and they hide again");
        emit_at(&pointer, "enter", 5.0, 300.0);
        assert!(chrome.is_revealed(), "coming into the window shows them");
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn hovering_the_timeline_does_not_pin_the_controls() {
    on_gtk_thread(|| {
        let chrome = Rc::new(ChromeVisibility::new());
        let (window, _host, controls) = controls_in_window(&chrome);
        emit_at(controls.seek.upcast_ref(), "enter", 200.0, 8.0);
        assert_eq!(chrome.pin_count.get(), 0, "the controls may still hide");
        window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn the_volume_readout_leaves_with_the_controls_under_a_resting_pointer() {
    on_gtk_thread(|| {
        let chrome = Rc::new(ChromeVisibility::new());
        let (window, host, controls) = controls_in_window(&chrome);
        let host = host.upcast::<gtk::Widget>();
        let readout = only_with_class(&host, "okp-volume-readout-pill");
        let capsule = only_with_class(&host, "okp-volume-capsule");

        emit_at(&capsule, "enter", 20.0, 10.0);
        assert!(readout.is_visible(), "hovering the volume shows its level");

        // What hiding the controls does to everything inside them.
        controls.osc_bar.set_sensitive(false);
        emit_at(&capsule, "motion", 20.0, 10.0);
        settle_main_loop(60);
        assert!(!readout.is_visible(), "the level stayed on the picture");

        controls.osc_bar.set_sensitive(true);
        emit_at(&capsule, "motion", 24.0, 10.0);
        assert!(readout.is_visible(), "the level is back with the controls");
        window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn typing_an_exact_volume_keeps_the_controls_up_until_it_ends() {
    on_gtk_thread(|| {
        let chrome = Rc::new(ChromeVisibility::new());
        let (window, host, _controls) = controls_in_window(&chrome);
        let host = host.upcast::<gtk::Widget>();
        emit_at(
            &only_with_class(&host, "okp-volume-capsule"),
            "enter",
            20.0,
            10.0,
        );
        settle_main_loop(10);
        only_with_class(&host, "okp-volume-readout")
            .downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        settle_main_loop(20);
        assert_eq!(chrome.pin_count.get(), 1, "typing holds the controls");

        only_with_class(&host, "okp-volume-readout-input")
            .downcast::<gtk::Entry>()
            .unwrap()
            .emit_activate();
        settle_main_loop(20);
        assert_eq!(chrome.pin_count.get(), 0, "and lets them go");
        window.destroy();
    });
}

//! Frame the shell's toplevels without styling popovers or desktop portals.
use super::*;

/// The title and controls already live in the content. On Wayland a hidden
/// titlebar enables GTK's CSD shadow allocation without adding a second row.
/// On X11 leave the exterior shadow to the window manager.
pub(crate) fn custom_title(window: &impl IsA<gtk::Window>) {
    let window = window.as_ref();
    window.add_css_class("okp-framed-window");
    let wayland = is_wayland_display(gtk::prelude::WidgetExt::display(window).type_().name());
    if wayland {
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        title.set_visible(false);
        window.set_titlebar(Some(&title));
    }
    window.set_decorated(wayland);
}

/// Something for GTK to draw, whatever else is on the window (#1923).
///
/// GTK draws a window only when that comes to anything at all. Over a film on its own Wayland surface
/// the window can be all see-through: the controls have faded and nothing else is open. Then GTK draws
/// nothing, and what it drew before stays: the screen of the last song lies over the film until the
/// mouse brings the controls back. One pixel without a colour is enough.
pub(crate) fn always_drawn() -> gtk::DrawingArea {
    let point = gtk::DrawingArea::new();
    point.set_content_width(1);
    point.set_content_height(1);
    point.set_halign(gtk::Align::Start);
    point.set_valign(gtk::Align::Start);
    point.set_can_target(false);
    point.set_draw_func(|_, _, _, _| {});
    point
}

/// Whether the desktop, not the application, owns the minimize, maximize and close buttons.
/// Desktops that decorate windows themselves (a tiling compositor's titlebar plugin, for
/// one) publish an empty `gtk-decoration-layout`, exactly as GTK's own header bars read it.
pub(crate) fn desktop_draws_window_buttons() -> bool {
    gtk::Settings::default()
        .and_then(|settings| settings.gtk_decoration_layout())
        .is_some_and(|layout| {
            !okp_core::shell_layout::decoration_layout_has_window_buttons(&layout)
        })
}

/// The window buttons the player draws itself: the ones the desktop's decoration layout
/// lists, or all of them where the toolkit publishes no layout.
pub(crate) fn application_window_buttons() -> okp_core::shell_layout::WindowButtons {
    gtk::Settings::default()
        .and_then(|settings| settings.gtk_decoration_layout())
        .map_or(okp_core::shell_layout::WindowButtons::ALL, |layout| {
            okp_core::shell_layout::decoration_layout_window_buttons(&layout)
        })
}

/// GTK can own the action buttons in the header, especially on file choosers.
/// Never replace that header or move its response buttons into the content.
pub(crate) fn native_title(window: &impl IsA<gtk::Window>) {
    let window = window.as_ref();
    window.add_css_class("okp-framed-window");
    window.add_css_class("okp-native-title");
}

pub(crate) fn command(window: &impl IsA<gtk::Window>) {
    let window = window.as_ref();
    if window.titlebar().is_some() {
        native_title(window);
    } else {
        custom_title(window);
    }
    window.add_css_class("okp-command-dialog");
    sync_command_theme(window);
    window.connect_map(sync_command_theme);
}

/// A command dialog (Open URL, Go to Time, Clear History, Export Clip) takes the look of
/// what it was opened over: the stage's dark glass over a video, the palette's own light
/// or dark surface over the browse pages.
fn sync_command_theme(window: &gtk::Window) {
    let dark = window
        .transient_for()
        .and_then(|parent| themed_root(parent.upcast_ref()))
        .map_or_else(
            || crate::palette::active_palette().is_dark(),
            |root| root.has_css_class("is-dark"),
        );
    if dark {
        window.add_css_class("is-dark");
        window.remove_css_class("is-light");
    } else {
        window.add_css_class("is-light");
        window.remove_css_class("is-dark");
    }
}

/// The player's themed root overlay, a few levels under its window.
fn themed_root(window: &gtk::Widget) -> Option<gtk::Widget> {
    let mut level = vec![window.clone()];
    for _ in 0..5 {
        let mut next = Vec::new();
        for widget in level {
            if widget.has_css_class("okp-root") {
                return Some(widget);
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                next.push(current);
            }
        }
        level = next;
    }
    None
}

/// Draw on top of opaque content. No layout space or input belongs to the line.
pub(crate) fn add_outline(layer: &gtk::Overlay) {
    let outline = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    outline.add_css_class("okp-window-outline");
    outline.set_can_target(false);
    layer.add_overlay(&outline);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{on_gtk_thread, settle_main_loop};

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_window_with_nothing_on_it_is_drawn_all_the_same() {
        on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder()
                .default_width(320)
                .default_height(180)
                .build();
            let content = gtk::Overlay::new();
            let screen = gtk::Label::new(Some("No lyrics found"));
            content.add_overlay(&screen);
            crate::window::install_resize_frame(&window, &content, &[]);
            window.present();
            settle_main_loop(40);
            let layer = window.child().unwrap();
            // As in a window that fills the screen.
            let mut child = layer.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if widget.has_css_class("okp-window-outline") {
                    widget.set_visible(false);
                }
            }
            let drawn = || {
                settle_main_loop(40);
                let snapshot = gtk::Snapshot::new();
                gtk::WidgetPaintable::new(Some(&layer)).snapshot(&snapshot, 320.0, 180.0);
                snapshot.to_node().is_some()
            };
            assert!(drawn());
            screen.set_visible(false);
            assert!(
                drawn(),
                "GTK would leave the screen of the song where it was"
            );
        });
    }
}

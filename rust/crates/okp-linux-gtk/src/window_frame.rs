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
}

/// Draw on top of opaque content. No layout space or input belongs to the line.
pub(crate) fn add_outline(layer: &gtk::Overlay) {
    let outline = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    outline.add_css_class("okp-window-outline");
    outline.set_can_target(false);
    layer.add_overlay(&outline);
}

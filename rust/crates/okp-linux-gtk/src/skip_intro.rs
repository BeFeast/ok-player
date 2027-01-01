//! «Skip intro» over an episode of the library (#1914). When it is there and where it goes is the rule
//! of `okp_core::jellyfin::skip_intro`; this draws it and seeks after a press. It stands above the lines
//! of the subtitles where the controls raise them to, and stays there while the controls are hidden too.

use super::*;
use okp_core::jellyfin;

/// From the line that the subtitles stand on up to the button, in parts of the height: two lines and
/// some air.
const ABOVE_SUBTITLES: f64 = 0.17;
/// Subtitles that are set high do not take it along to the top bar.
const HIGHEST: f64 = 0.7;
/// Air to the edge of the window, and to a panel.
const EDGE: i32 = 24;
/// Left and right of what is in the button, with its border: see `okp-skip-intro` in `css.rs`.
const PADDING: i32 = 34;

pub(crate) struct SkipIntro {
    button: gtk::Button,
    state: Rc<RefCell<PlayerState>>,
    /// Panels on the right edge. The button stands beside an open one.
    right_panels: RefCell<Vec<gtk::Revealer>>,
    /// It was pressed just now: nobody sees it any more, and it still takes the second click of a
    /// double click. Without that the picture would get it, which pauses or fills the screen.
    leaving: Cell<bool>,
}

/// The film of the library that plays, its clock and its length.
fn playing(state: &PlayerState) -> Option<(String, f64, f64)> {
    let plays = state.media_load_state == network_media::MediaLoadState::Playing;
    let url = state.current_url.as_ref().filter(|_| plays)?;
    let playback = state.mpv.as_ref()?.observed_playback_state();
    Some((url.clone(), playback.time_pos?, playback.duration?))
}

fn goes_to(state: &PlayerState, pressed: bool) -> Option<f64> {
    let (url, at, length) = playing(state)?;
    jellyfin::skip_intro(&url, at, length, pressed)
}

/// Where the lower edge stands over the lower edge of the picture, with and without the controls: it
/// never moves while the viewer aims at it. `subtitles` is the `sub-pos` of the settings.
fn margin(height: i32, subtitles: f64) -> i32 {
    let height = f64::from(height);
    let lift =
        okp_core::subtitle_lift::for_surface(height, OSC_CLEARANCE_DIP, OSC_SUBTITLE_LIFT_PERCENT);
    let raised = 1.0 - okp_core::subtitle_lift::apply_to_position(subtitles, lift) / 100.0;
    let margin = height * (raised + ABOVE_SUBTITLES).min(HIGHEST);
    (margin as i32).max(SIDE_PANEL_BOTTOM_INSET + 10)
}

impl SkipIntro {
    pub(crate) fn new(state: &Rc<RefCell<PlayerState>>) -> Rc<Self> {
        let button = gtk::Button::new();
        button.add_css_class("okp-skip-intro");
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&gtk::Image::from_icon_name(
            "okp-media-skip-forward-symbolic",
        ));
        content.append(&gtk::Label::new(Some("Skip intro")));
        button.set_child(Some(&content));
        button.update_property(&[gtk::accessible::Property::Label("Skip intro")]);
        button.set_halign(gtk::Align::End);
        button.set_valign(gtk::Align::End);
        button.set_margin_start(EDGE);
        button.set_margin_end(EDGE);
        // Space and the arrows keep driving the player after a click.
        button.set_focus_on_click(false);
        button.set_focusable(false);
        button.set_visible(false);
        let skip = Rc::new(Self {
            button,
            state: Rc::clone(state),
            right_panels: RefCell::default(),
            leaving: Cell::new(false),
        });
        let pressed = Rc::downgrade(&skip);
        skip.button.connect_clicked(move |_| {
            if let Some(skip) = pressed.upgrade() {
                skip.press();
            }
        });
        skip
    }

    pub(crate) fn widget(&self) -> &gtk::Button {
        &self.button
    }

    pub(crate) fn stand_clear_of(&self, panel: &gtk::Revealer) {
        self.right_panels.borrow_mut().push(panel.clone());
    }

    /// Return does what a click does, while the viewer sees the button. Returns whether it was there.
    pub(crate) fn press(self: &Rc<Self>) -> bool {
        if !self.button.is_visible() || self.leaving.get() || self.beside_panels().is_none() {
            return false;
        }
        self.leaving.set(true);
        self.button.set_opacity(0.0);
        let double_click = self.button.settings().gtk_double_click_time().max(0);
        let skip = Rc::downgrade(self);
        glib::timeout_add_local_once(
            Duration::from_millis(double_click as u64 + 100),
            move || {
                if let Some(skip) = skip.upgrade() {
                    skip.leaving.set(false);
                    skip.button.set_visible(false);
                    skip.button.set_opacity(1.0);
                }
            },
        );
        let target = goes_to(&self.state.borrow(), true);
        if let Some(target) = target {
            seek_absolute(&self.state, target);
        }
        target.is_some()
    }

    /// How far from the right edge the button stands clear of the open panels, or nothing when they
    /// leave no room for it.
    fn beside_panels(&self) -> Option<i32> {
        let Some(stage) = self.button.parent() else {
            return Some(EDGE);
        };
        let panels = self.right_panels.borrow();
        let open = panels.iter().filter(|panel| panel.reveals_child());
        let covered = open
            .filter_map(|panel| panel.compute_bounds(&stage))
            .map(|panel| stage.width() - panel.x() as i32)
            .max()
            .unwrap_or(0);
        // What is in it: a button that is not shown has no size.
        let inside = self.button.child()?;
        let own = inside.measure(gtk::Orientation::Horizontal, -1).1 + PADDING;
        (covered + own + 2 * EDGE <= stage.width()).then_some(covered + EDGE)
    }

    /// Follow the film. `offered` is false while a page or the mini player owns the window.
    /// `height`: of the window. `subtitles`: see [`margin`].
    pub(crate) fn update(&self, offered: bool, height: i32, subtitles: f64) {
        // Asked also while it is not offered: the rule has to hear of each seek.
        let target = goes_to(&self.state.borrow(), false);
        if self.leaving.get() {
            return;
        }
        let place = self.beside_panels().filter(|_| offered && target.is_some());
        if let Some(from_right) = place {
            self.button.set_margin_end(from_right);
            self.button.set_margin_bottom(margin(height, subtitles));
        }
        self.button.set_visible(place.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_stands_above_two_lines_of_subtitles_that_the_controls_have_raised() {
        // 16 % for the controls, and the lines.
        assert_eq!(margin(1_080, 100.0), 356);
        // In a low window the controls raise the subtitles by more.
        assert_eq!(margin(400, 100.0), 156);
        assert_eq!(margin(200, 100.0), 124);
        // Subtitles in the middle of the picture leave it below the top bar.
        assert_eq!(margin(1_000, 20.0), 700);
    }
}

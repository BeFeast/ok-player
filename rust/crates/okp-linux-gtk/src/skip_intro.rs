//! «Skip intro» over an episode of the library (#1914). When it is there and where it goes is the rule
//! of `okp_core::jellyfin::skip_intro`; this draws it and seeks after a press. It stands above the lines
//! of the subtitles, and is there while the controls are hidden too.

use super::*;
use okp_core::jellyfin;

/// From the line that the subtitles stand on up to the button, in parts of the height: two lines and
/// some air.
const ABOVE_SUBTITLES: f64 = 0.25;
/// Subtitles that are set high do not take it along to the top bar.
const HIGHEST: f64 = 0.7;

pub(crate) struct SkipIntro {
    button: gtk::Button,
    state: Rc<RefCell<PlayerState>>,
    /// Panels on the right edge. While one is open the button stands on the left.
    right_panels: RefCell<Vec<gtk::Revealer>>,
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

/// Where the lower edge stands over the lower edge of the picture. `subtitles` is the `sub-pos` that is
/// in force, which is higher while the controls are there.
fn margin(height: i32, subtitles: f64, controls: bool) -> i32 {
    let raised = (100.0 - subtitles.clamp(0.0, 100.0)) / 100.0;
    let margin = f64::from(height) * (raised + ABOVE_SUBTITLES).min(HIGHEST);
    let least = if controls {
        SIDE_PANEL_BOTTOM_INSET + 10
    } else {
        24
    };
    (margin as i32).max(least)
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
        button.set_margin_start(24);
        button.set_margin_end(24);
        // Space and the arrows keep driving the player after a click.
        button.set_focus_on_click(false);
        button.set_focusable(false);
        button.set_visible(false);
        let skip = Rc::new(Self {
            button,
            state: Rc::clone(state),
            right_panels: RefCell::default(),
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

    /// Return does what a click does, while the button is on the screen. Returns whether it was.
    pub(crate) fn press(&self) -> bool {
        if !self.button.is_visible() {
            return false;
        }
        self.button.set_visible(false);
        let target = goes_to(&self.state.borrow(), true);
        if let Some(target) = target {
            seek_absolute(&self.state, target);
        }
        target.is_some()
    }

    /// Follow the film. `offered` is false while a page or the mini player owns the window.
    /// `height`: of the window. `subtitles`: where they stand now, see [`margin`].
    pub(crate) fn update(&self, offered: bool, height: i32, subtitles: f64, controls: bool) {
        // Asked also while it is not offered: the rule has to hear of each seek.
        let target = goes_to(&self.state.borrow(), false);
        if !offered || target.is_none() {
            self.button.set_visible(false);
            return;
        }
        let panels = self.right_panels.borrow();
        let right_taken = panels.iter().any(gtk::Revealer::reveals_child);
        self.button.set_halign(if right_taken {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        self.button
            .set_margin_bottom(margin(height, subtitles, controls));
        self.button.set_visible(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_stands_above_two_lines_of_subtitles_with_and_without_the_controls() {
        assert_eq!(margin(1_080, 100.0, false), 270);
        // The controls raise the subtitles by 16 %, and the button goes along.
        assert_eq!(margin(1_080, 84.0, true), 442);
        // A low window: above the controls in any case.
        assert_eq!(margin(200, 100.0, true), SIDE_PANEL_BOTTOM_INSET + 10);
        // Subtitles in the middle of the picture leave it below the top bar.
        assert_eq!(margin(1_000, 20.0, false), 700);
    }
}

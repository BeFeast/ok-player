//! What is opened next never shows the picture of the video before (#1920).
//!
//! The engine keeps its last picture until another one comes. A song may have none, and a page of a site
//! needs seconds for its first one. So a black cover lies over the video from the moment something
//! else is opened until the engine has a picture of that. It covers the picture of every video, not
//! only of a private session: nobody has to know where a picture came from.

use super::*;

#[derive(Clone)]
pub(crate) struct PictureCover {
    widget: gtk::Box,
    state: std::rc::Weak<RefCell<PlayerState>>,
    /// It looks at every frame of the window whether it may go.
    looking: Rc<Cell<bool>>,
    /// How often the private session had been switched when the last source was opened.
    switches: Rc<Cell<u64>>,
}

/// The engine shows the source that is open, and that has a picture.
fn has_own_picture(state: &PlayerState) -> bool {
    let entry = state.current_engine_entry;
    // While an address is looked up the engine still has the source before.
    let loads = state.media_load_state == network_media::MediaLoadState::Loading;
    if entry.is_none() && (loads || !playback::has_loaded_media_state(state)) {
        return false;
    }
    let mpv = state.mpv.as_ref();
    mpv.is_some_and(|mpv| mpv.shows_picture_since(entry))
}

/// A picture is there, or may come any moment. Not for a song that plays, and not when nothing is open.
fn waits_for_picture(state: &PlayerState) -> bool {
    match state.media_load_state {
        network_media::MediaLoadState::Loading => true,
        network_media::MediaLoadState::Playing => {
            let mpv = state.mpv.as_ref();
            mpv.is_some_and(|mpv| mpv.observed_video_dimensions().is_some())
                || has_own_picture(state)
        }
        _ => false,
    }
}

impl PictureCover {
    pub(crate) fn new(state: &Rc<RefCell<PlayerState>>) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.add_css_class("okp-picture-cover");
        widget.set_can_target(false);
        widget.set_hexpand(true);
        widget.set_vexpand(true);
        widget.set_visible(false);
        Self {
            widget,
            state: Rc::downgrade(state),
            looking: Rc::default(),
            switches: Rc::default(),
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// `next` is opened, or nothing any more. The next frame of the window has the cover. The same source
    /// right after itself, as a repeat or a retry, keeps its picture: black would only flash.
    pub(crate) fn opens(&self, state: &PlayerState, next: Option<&PlaylistItem>) {
        let switches = state.private_switches;
        let again = switches == self.switches.replace(switches)
            && match next {
                Some(PlaylistItem::Local(path)) => state.current_file.as_ref() == Some(path),
                Some(PlaylistItem::Url(url)) => state.current_url.as_ref() == Some(url),
                None => false,
            };
        if !again {
            self.widget.set_visible(true);
        }
        if self.widget.is_visible() {
            self.look();
        }
    }

    /// A song that played may have a picture after all: the viewer turned one on.
    pub(crate) fn follow(&self, state: &PlayerState) {
        if self.widget.is_visible() && !self.looking.get() && waits_for_picture(state) {
            self.look();
        }
    }

    /// Take the cover off as soon as the source has a picture of its own. A song never has: then the
    /// cover stays, and nobody looks any more.
    fn look(&self) {
        if self.looking.replace(true) {
            return;
        }
        let (looking, state) = (Rc::clone(&self.looking), self.state.clone());
        let drawn = Cell::new(false);
        self.widget.add_tick_callback(move |cover, _| {
            let Some(state) = state.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // Somebody opens something right now. The next frame tells.
            let Ok(state) = state.try_borrow() else {
                return glib::ControlFlow::Continue;
            };
            if has_own_picture(&state) {
                // The engine has put it out, and the surface may still have the one before.
                if !drawn.replace(true) {
                    crate::mpv_bridge::render_picture_again(&state);
                    return glib::ControlFlow::Continue;
                }
                cover.set_visible(false);
            } else {
                drawn.set(false);
                if waits_for_picture(&state) {
                    return glib::ControlFlow::Continue;
                }
            }
            looking.set(false);
            glib::ControlFlow::Break
        });
    }
}

#[cfg(test)]
mod tests;

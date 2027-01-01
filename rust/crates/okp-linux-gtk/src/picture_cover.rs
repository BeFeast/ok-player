//! What is opened next never shows the picture of the video before (#1920).
//!
//! The engine keeps its last picture until another one comes. A song has none, and a page of a site
//! needs seconds for its first one. So a black cover lies over the video from the moment something
//! else is opened until the engine has a picture of that. It covers the picture of every video, not
//! only of a private session: nobody has to know where a picture came from.
//!
//! A page needs seconds for its first picture, so the cover shows the thumbnail of that page in the
//! meantime (#2060): the one of the card that was pressed with the next frame, a saved one as soon as
//! it is read.

use super::*;

#[derive(Clone)]
pub(crate) struct PictureCover {
    widget: gtk::Box,
    /// The thumbnail of what opens, where its picture is going to be.
    thumbnail: gtk::Picture,
    /// The page that is opened next, and the picture its card has.
    offered: Rc<RefCell<Option<(String, gdk::Texture)>>>,
    /// The number of the last open. A saved thumbnail that is read for an earlier one shows nothing.
    opened: Rc<Cell<u64>>,
    /// Where the saved thumbnails are.
    saved: Option<PathBuf>,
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
        let thumbnail = gtk::Picture::new();
        // As the engine shows the video itself, so that nothing moves when it comes.
        thumbnail.set_content_fit(gtk::ContentFit::Contain);
        thumbnail.set_can_shrink(true);
        thumbnail.set_hexpand(true);
        thumbnail.set_vexpand(true);
        thumbnail.set_can_target(false);
        widget.append(&thumbnail);
        Self {
            widget,
            thumbnail,
            offered: Rc::default(),
            opened: Rc::default(),
            // Test players must never read the desktop user's pictures.
            saved: (!cfg!(test)).then(thumbnails::poster_cache_dir),
            state: Rc::downgrade(state),
            looking: Rc::default(),
            switches: Rc::default(),
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// The card of `url` is pressed, and this is its picture.
    pub(crate) fn offer(&self, url: String, picture: gdk::Texture) {
        self.offered.replace(Some((url, picture)));
    }

    /// Whether the viewer sees the thumbnail of what opens, and its first picture is still to come.
    pub(crate) fn waits_with_thumbnail(&self) -> bool {
        self.widget.is_visible() && self.looking.get() && self.thumbnail.paintable().is_some()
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
            self.thumbnail.set_paintable(gdk::Paintable::NONE);
            self.widget.set_visible(true);
        }
        self.opened.set(self.opened.get() + 1);
        let offered = self.offered.take();
        if self.widget.is_visible() {
            if let Some(PlaylistItem::Url(url)) = next {
                self.show_thumbnail(url, offered);
            }
            self.look();
        }
    }

    fn show_thumbnail(&self, url: &str, offered: Option<(String, gdk::Texture)>) {
        if let Some((_, picture)) = offered.filter(|(of, _)| of == url) {
            self.thumbnail.set_paintable(Some(&picture));
        }
        let Some(saved) = self.saved.clone() else {
            return;
        };
        // No thumbnail is kept under the address of a film of a server.
        if okp_core::jellyfin::is_direct_play(url) {
            return;
        }
        let url = url.to_owned();
        let (opened, number) = (Rc::clone(&self.opened), self.opened.get());
        let (cover, thumbnail) = (self.widget.downgrade(), self.thumbnail.clone());
        glib::spawn_future_local(async move {
            let read = gtk::gio::spawn_blocking(move || {
                let file = okp_core::url_poster::cached_url_poster(&saved, &url)?;
                gdk::Texture::from_filename(file).ok()
            });
            let Some(picture) = read.await.ok().flatten() else {
                return;
            };
            let waits = cover.upgrade().is_some_and(|cover| cover.is_visible());
            // The card's own is small. It stays when the saved one is no better.
            let shown = thumbnail.paintable().map_or(0, |it| it.intrinsic_width());
            if waits && opened.get() == number && picture.width() > shown {
                thumbnail.set_paintable(Some(&picture));
            }
        });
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
        let (opened, thumbnail) = (Rc::clone(&self.opened), self.thumbnail.clone());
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
                thumbnail.set_paintable(gdk::Paintable::NONE);
            } else {
                drawn.set(false);
                if waits_for_picture(&state) {
                    return glib::ControlFlow::Continue;
                }
                // The card that says why it did not open has nothing behind it.
                if state.media_load_state != network_media::MediaLoadState::Playing {
                    opened.set(opened.get() + 1);
                    thumbnail.set_paintable(gdk::Paintable::NONE);
                }
            }
            looking.set(false);
            glib::ControlFlow::Break
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;

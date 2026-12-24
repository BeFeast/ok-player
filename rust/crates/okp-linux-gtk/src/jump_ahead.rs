//! YouTube's "Jump ahead" dot on the timeline, with the button that jumps to it. The player
//! never jumps by itself, and after a jump the button leads back.

use super::*;
use okp_core::jump_ahead::{self as core, JumpAhead, JumpOffer, JumpPoint};

type Fetched = Option<Vec<JumpPoint>>;

pub(crate) struct JumpAheadControl {
    button: gtk::Button,
    jumps: Rc<RefCell<JumpAhead>>,
    source: RefCell<Option<String>>,
    /// The answer for `source`, until it has arrived.
    pending: RefCell<Option<mpsc::Receiver<Fetched>>>,
    /// YouTube gave no points, so the publisher's ad chapters stand in.
    from_chapters: Cell<bool>,
    chapters: RefCell<Vec<Chapter>>,
    /// Panels on the right edge. While one is open the button stands on the left.
    right_panels: RefCell<Vec<gtk::Revealer>>,
}

/// Not one that waits for Play: the engine can still show the time of what played before it.
pub(crate) fn page_that_plays(state: &PlayerState) -> Option<&String> {
    let plays = state.media_load_state == crate::network_media::MediaLoadState::Playing;
    let url = state.current_url.as_ref().filter(|_| plays)?;
    (youtube_open::is_youtube_url(url) && position(state).is_some()).then_some(url)
}

fn position(state: &PlayerState) -> Option<f64> {
    state.mpv.as_ref()?.observed_playback_state().time_pos
}

fn fetch_in_background(url: String) -> Option<mpsc::Receiver<Fetched>> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("okp-yt-jump".to_owned())
        .spawn(move || {
            let _ = sender.send(core::fetch(&url));
        })
        .ok()
        .map(|_| receiver)
}

impl JumpAheadControl {
    pub(crate) fn new(state: &Rc<RefCell<PlayerState>>) -> Self {
        let button = gtk::Button::new();
        button.add_css_class("okp-jump-ahead");
        button.set_halign(gtk::Align::End);
        button.set_valign(gtk::Align::End);
        button.set_margin_start(24);
        button.set_margin_end(24);
        button.set_margin_bottom(SIDE_PANEL_BOTTOM_INSET + 10);
        // Space and the arrows keep driving the player after a click.
        button.set_focus_on_click(false);
        button.set_focusable(false);
        button.set_visible(false);

        let jumps = Rc::new(RefCell::new(JumpAhead::default()));
        let click_jumps = Rc::clone(&jumps);
        let click_state = Rc::clone(state);
        button.connect_clicked(move |_| {
            let position = position(&click_state.borrow());
            let target = position.and_then(|position| click_jumps.borrow_mut().take(position));
            if let Some(target) = target {
                seek_absolute(&click_state, target);
            }
        });
        Self {
            button,
            jumps,
            source: RefCell::new(None),
            pending: RefCell::new(None),
            from_chapters: Cell::new(false),
            chapters: RefCell::new(Vec::new()),
            right_panels: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Button {
        &self.button
    }

    pub(crate) fn stand_clear_of(&self, panel: &gtk::Revealer) {
        self.right_panels.borrow_mut().push(panel.clone());
    }

    /// Ask YouTube once per opened video, after it has begun to play.
    fn follow_source(&self, state: &PlayerState) {
        let url = page_that_plays(state);
        if self.source.borrow().as_ref() != url {
            self.source.replace(url.cloned());
            self.from_chapters.set(false);
            self.chapters.replace(Vec::new());
            self.jumps.borrow_mut().set_points(Vec::new());
            self.pending
                .replace(url.cloned().and_then(fetch_in_background));
        }
        let answer = match self.pending.borrow().as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(answer)) => Some(answer.unwrap_or_default()),
            Some(Err(mpsc::TryRecvError::Disconnected)) => Some(Vec::new()),
            Some(Err(mpsc::TryRecvError::Empty)) | None => None,
        };
        if let Some(points) = answer {
            self.pending.replace(None);
            self.from_chapters.set(points.is_empty());
            self.jumps.borrow_mut().set_points(points);
        }
        if self.from_chapters.get()
            && let Some(mpv) = state.mpv.as_ref()
        {
            let chapters = mpv.observed_chapters();
            if *self.chapters.borrow() != chapters {
                let titles: Vec<(f64, Option<&str>)> = chapters
                    .iter()
                    .map(|chapter| (chapter.time, chapter.title.as_deref()))
                    .collect();
                self.jumps
                    .borrow_mut()
                    .set_points(core::from_ad_chapters(&titles));
                self.chapters.replace(chapters);
            }
        }
    }

    /// Follow the playhead. `offered` is false while the controls are hidden, or while a page
    /// or the mini player owns the window. Returns where the dot stands.
    pub(crate) fn update(&self, state: &Rc<RefCell<PlayerState>>, offered: bool) -> Option<f64> {
        let position = {
            let state = state.borrow();
            self.follow_source(&state);
            position(&state)
        };
        let mut jumps = self.jumps.borrow_mut();
        let dot = position.and_then(|position| jumps.dot(position));
        let offer = position.and_then(|position| jumps.offer(position));
        drop(jumps);
        let Some(offer) = offer.filter(|_| offered) else {
            self.button.set_visible(false);
            return dot;
        };
        let label = match offer {
            JumpOffer::Ahead { to } => format!("Jump ahead to {}", time_code::format(to)),
            JumpOffer::Back { to } => format!("Back to {}", time_code::format(to)),
        };
        if self.button.label().as_deref() != Some(label.as_str()) {
            self.button.set_label(&label);
        }
        let right_taken = self
            .right_panels
            .borrow()
            .iter()
            .any(gtk::Revealer::reveals_child);
        self.button.set_halign(if right_taken {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        self.button.set_visible(true);
        dot
    }
}

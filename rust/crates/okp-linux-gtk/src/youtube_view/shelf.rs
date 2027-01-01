//! «Next step»: a shelf above For Me with the videos that a service of the viewer's own suggests, and
//! the viewer's word on each. Without a service, and while it does not answer, there is no shelf, and
//! the page is as it was. Nothing here waits for the service.
use super::fold::Fold;
use super::*;
use okp_core::video_suggestions::{self as suggestions, Service, Suggestion, Vote, Votes};
use std::collections::BTreeSet;

/// A suggestion is for now. After this it is asked for again, and gone if nobody answers.
const FRESH: Duration = Duration::from_secs(6 * 60 * 60);
/// A service that did not answer is asked again with a later visit.
const RETRY: Duration = Duration::from_secs(5 * 60);
/// How long the shelf takes to come to a page that is there, in milliseconds.
const SLIDE: u32 = 220;
/// The service hears of a vote when the cards stand still, and of several in a row at once.
const TELL_DELAY: Duration = Duration::from_millis(400);

/// A suggested video as its card shows it.
#[derive(Clone, PartialEq)]
struct Offer {
    video: FeedVideo,
    suggestion: Suggestion,
    liked: bool,
}

impl Offer {
    /// The card looks the same but for the mark of Yes.
    fn reads_like(&self, other: &Self) -> bool {
        let plain = |it: &Self| Suggestion {
            vote: None,
            ..it.suggestion.clone()
        };
        self.video == other.video && plain(self) == plain(other)
    }
}

#[derive(Default)]
pub(super) struct Shelf {
    service: Option<Service>,
    votes: Votes,
    suggestions: Vec<Suggestion>,
    /// The one that was voted away last, and its place, for Undo.
    away: Option<(usize, Suggestion)>,
    /// When it was asked last, and whether it answered.
    asked: Option<(Instant, bool)>,
    /// An answer to an earlier question does not count.
    serial: u64,
    /// What is on the page now, and the width it was made for.
    drawn: (Vec<Offer>, i32),
    cards: Vec<Card>,
    line: Option<gtk::Box>,
    /// The next ones come from the service, to a page that is already there.
    arrives: bool,
    /// The last vote that is to be told.
    turn: u64,
}

/// One video on the page, in a place that opens and closes.
struct Card {
    offer: Offer,
    slot: Fold,
    picture: gtk::Picture,
    yes: gtk::Button,
}

/// What the page is asked for by the settings.
pub(super) fn settings_directory(player: &PlayerState) -> Option<PathBuf> {
    player.settings.path().parent().map(Path::to_owned)
}

impl YoutubeView {
    /// The settings name another service or none. What the one before suggested goes at once.
    pub fn suggestions_changed(self: &Rc<Self>) {
        {
            let mut shelf = self.shelf.borrow_mut();
            shelf.serial += 1;
            shelf.suggestions.clear();
            shelf.asked = None;
        }
        // It was the word of the service before. The one that is there now says its own.
        self.keep_away(BTreeSet::new());
        self.render_shelf();
        if self.started.get() {
            self.ask_for_suggestions();
        }
    }
    fn keep_away(self: &Rc<Self>, ids: BTreeSet<String>) {
        let changes = self.data.borrow_mut().keep_away(ids);
        if changes && (self.started.get() || self.prepared.get() >= 0) {
            self.render_rail();
            self.render_feed();
        }
    }
    /// A private session reads nothing of it, and nothing is asked or told in one.
    pub(super) fn close_shelf(&self) {
        let serial = self.shelf.borrow().serial + 1;
        self.shelf.replace(Shelf {
            serial,
            ..Shelf::default()
        });
        clear(&self.shelf_box);
        self.shelf_box.set_visible(false);
    }
    pub(super) fn ask_for_suggestions(self: &Rc<Self>) {
        if self.is_private() {
            return;
        }
        let Some(player) = self.player.upgrade() else {
            return;
        };
        let directory = settings_directory(&player.borrow());
        let service = directory.as_deref().and_then(Service::load);
        let service = service.filter(|service| service.on);
        let (serial, watched, anew) = {
            let mut shelf = self.shelf.borrow_mut();
            if shelf.service != service {
                shelf.suggestions.clear();
                shelf.asked = None;
                shelf.service.clone_from(&service);
            }
            if service.is_some() && shelf.votes.is_empty() {
                let data = self.data.borrow();
                let state = data.store.user_state_path();
                shelf.votes = state.parent().map(Votes::load).unwrap_or_default();
            }
            let rest = |answered| if answered { FRESH } else { RETRY };
            if shelf
                .asked
                .is_some_and(|(at, answered)| at.elapsed() < rest(answered))
            {
                return;
            }
            // Some are on the page, and it is asked only for a free place.
            let anew = shelf.asked.is_none() && !shelf.suggestions.is_empty();
            shelf.serial += 1;
            shelf.asked = Some((Instant::now(), false));
            let watched = self.seen_suggestions(&shelf.suggestions);
            (shelf.serial, watched, anew)
        };
        let Some(service) = service else {
            self.render_shelf();
            return;
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (asked, told) = (service.clone(), watched.clone());
            let reply = gtk::gio::spawn_blocking(move || suggestions::ask(&asked, &watched));
            let reply = reply.await.ok().flatten();
            let Some(view) = weak.upgrade().filter(|view| view.is_asking(serial)) else {
                return;
            };
            let (reply, unwanted) = match reply {
                Some(reply) => (Some(reply.suggestions), reply.unwanted),
                None => (None, None),
            };
            let seen = {
                let mut shelf = view.shelf.borrow_mut();
                shelf.asked = Some((Instant::now(), reply.is_some() || anew));
                shelf.suggestions = match reply {
                    Some(reply) if anew => suggestions::in_place(&shelf.suggestions, reply),
                    // The place stays free. The others are as good as a moment ago.
                    None if anew => std::mem::take(&mut shelf.suggestions),
                    // Also none: the ones from six hours ago are for then.
                    reply => reply.unwrap_or_default(),
                };
                shelf.arrives = shelf.cards.is_empty();
                view.seen_suggestions(&shelf.suggestions)
            };
            if let Some(unwanted) = unwanted {
                view.keep_away(unwanted);
            }
            view.render_shelf();
            view.tell_votes();
            // Seen before this start of the player: the service has others for their places.
            if seen.iter().any(|id| !told.contains(id)) {
                view.ask_anew();
            }
        });
    }
    /// A place on the shelf is free: the service has another one for it.
    pub(super) fn ask_anew(self: &Rc<Self>) {
        self.shelf.borrow_mut().asked = None;
        self.ask_for_suggestions();
    }
    /// A video was watched to the end.
    pub(super) fn suggestion_seen(self: &Rc<Self>, id: &str) {
        let suggested = self.shelf.borrow().suggestions.iter().any(|it| it.id == id);
        if suggested {
            // The player is still at the end of the video.
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(view) = weak.upgrade() {
                    view.ask_anew();
                }
            });
        }
    }
    fn seen_suggestions(&self, suggestions: &[Suggestion]) -> Vec<String> {
        let data = self.data.borrow();
        let state = data.manager.state();
        let seen = suggestions.iter().map(|it| it.id.clone());
        seen.filter(|id| state.is_completed(id)).collect()
    }
    /// Neither the session nor the service is another one by now.
    fn is_asking(&self, serial: u64) -> bool {
        self.shelf.borrow().serial == serial && !self.is_private()
    }
    /// Votes that the service does not have yet, also those of an earlier start.
    fn tell_votes(self: &Rc<Self>) {
        if self.is_private() {
            return;
        }
        let (service, votes, serial) = {
            let shelf = self.shelf.borrow();
            let Some(service) = shelf.service.clone() else {
                return;
            };
            (service, shelf.votes.untold(), shelf.serial)
        };
        if votes.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let told = gtk::gio::spawn_blocking(move || suggestions::tell(&service, votes));
            let told = told.await.unwrap_or_default();
            if let Some(view) = weak.upgrade().filter(|view| view.is_asking(serial)) {
                // Not written down: it is told once more, and the service takes it as the same.
                let _ = view.shelf.borrow_mut().votes.told(&told);
                if !told.is_empty() {
                    view.ask_anew();
                }
            }
        });
    }
    fn vote(self: &Rc<Self>, id: &str, vote: Vote) {
        if self.is_private() {
            return;
        }
        if self.shelf.borrow_mut().votes.cast(id, vote).is_err() {
            self.toast.show("Could not save your answer");
            return;
        }
        {
            let shelf = &mut *self.shelf.borrow_mut();
            // Those that were voted away before have no place any more, also when the service did not
            // answer since. Undo counts from what is to be seen.
            let votes = &shelf.votes;
            shelf
                .suggestions
                .retain(|it| it.id == id || !votes.of(&it.id).is_some_and(Vote::hides));
            let place = shelf.suggestions.iter().position(|it| it.id == id);
            match place {
                Some(place) if vote.hides() => {
                    shelf.away = Some((place, shelf.suggestions[place].clone()));
                }
                // The service has given its place to another one meanwhile.
                None if vote == Vote::Clear => {
                    if let Some((place, it)) = shelf.away.take_if(|(_, it)| it.id == id) {
                        let place = place.min(shelf.suggestions.len());
                        shelf
                            .suggestions
                            .insert(place, Suggestion { vote: None, ..it });
                    }
                }
                _ => {}
            }
        }
        self.render_shelf();
        let message = match vote {
            Vote::Yes => "More like this",
            Vote::No => "Not for you",
            Vote::Known => "Already known",
            Vote::Clear => "Undone",
        };
        if vote.hides() {
            let (weak, id) = (Rc::downgrade(self), id.to_owned());
            self.toast.show_with_action(message, "Undo", move || {
                if let Some(view) = weak.upgrade() {
                    view.vote(&id, Vote::Clear);
                }
            });
        } else {
            self.toast.show(message);
        }
        let turn = {
            let mut shelf = self.shelf.borrow_mut();
            shelf.turn += 1;
            shelf.turn
        };
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(TELL_DELAY, move || {
            if let Some(view) = weak.upgrade().filter(|it| it.shelf.borrow().turn == turn) {
                view.tell_votes();
            }
        });
    }
    /// What the shelf has to show: not what the viewer has seen, hidden or voted away, whatever the
    /// service says.
    fn offers(&self) -> Vec<Offer> {
        let data = self.data.borrow();
        let fits = data.feed == FeedKind::ForMe && self.search.text().trim().is_empty();
        // Not `is_private`: a session that begins draws the page while the player is being changed.
        if !fits || data.private {
            return Vec::new();
        }
        let state = data.manager.state();
        let shelf = self.shelf.borrow();
        let words = state.hidden_words();
        let offer = |suggestion: &Suggestion| {
            let id = &suggestion.id;
            let vote = if shelf.votes.knows(id) {
                shelf.votes.of(id)
            } else {
                suggestion.vote
            };
            let video = FeedVideo {
                video_id: id.clone(),
                title: suggestion.title.clone()?,
                channel_name: suggestion.author.clone(),
                thumbnail_url: picture_of(id),
                duration_seconds: suggestion.seconds,
                ..FeedVideo::default()
            };
            let hidden =
                state.hidden_videos.get(id).is_some_and(|mark| mark.hidden) || data.is_unwanted(id);
            let seen = watch_status(&video, state) == WatchStatus::Viewed;
            let about = [
                &suggestion.title,
                &suggestion.author,
                &suggestion.goal,
                &suggestion.learn,
                &Some(suggestion.reason.clone()),
            ];
            let unwanted = about.into_iter().flatten().any(|it| words.hide(it));
            (!hidden && !seen && !unwanted && !vote.is_some_and(Vote::hides)).then(|| Offer {
                video,
                suggestion: suggestion.clone(),
                liked: vote == Some(Vote::Yes),
            })
        };
        shelf.suggestions.iter().filter_map(offer).collect()
    }
    pub(super) fn render_shelf(self: &Rc<Self>) {
        let offers = self.offers();
        let width = (self.pane_width() - 60).clamp(240, 430);
        let arrives = std::mem::take(&mut self.shelf.borrow_mut().arrives);
        let (same, in_place) = {
            let shelf = self.shelf.borrow();
            let same = shelf.drawn == (offers.clone(), width);
            (
                same,
                !offers.is_empty() && !shelf.cards.is_empty() && shelf.drawn.1 == width,
            )
        };
        if same {
            return;
        }
        if in_place {
            self.change_shelf(offers, width);
            return;
        }
        clear(&self.shelf_box);
        self.shelf_box.set_visible(!offers.is_empty());
        let line = row(0);
        let cards: Vec<Card> = offers
            .iter()
            .map(|it| self.slot_card(it, width, true))
            .collect();
        if !offers.is_empty() {
            self.shelf_box.append(&label("Next step", "yt-title"));
            for card in &cards {
                line.append(&card.slot);
            }
            let strip = gtk::ScrolledWindow::builder()
                .vscrollbar_policy(gtk::PolicyType::Never)
                .hscrollbar_policy(gtk::PolicyType::Automatic)
                .child(&line)
                .build();
            strip.add_css_class("yt-shelf-strip");
            let weak = Rc::downgrade(self);
            strip.hadjustment().connect_value_changed(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.thumbnails.pump(&view.scroller);
                }
            });
            self.shelf_box.append(&strip);
            fit_height(&line, &cards);
        }
        {
            let mut shelf = self.shelf.borrow_mut();
            shelf.drawn = (offers, width);
            shelf.cards = cards;
            shelf.line = Some(line);
        }
        // With the page it is there at once. Later it makes its room, and the feed does not jump.
        self.shelf_slot.set_transition_duration(0);
        self.shelf_slot.set_reveal_child(!arrives);
        self.shelf_slot.set_transition_duration(SLIDE);
        self.shelf_slot.set_reveal_child(true);
        self.want_shelf_pictures();
        // Its pictures have a place only after the next layout.
        self.restore();
    }
    /// Only the cards that differ change. The others keep their pictures, and the strip its place.
    fn change_shelf(self: &Rc<Self>, offers: Vec<Offer>, width: i32) {
        let (before, line) = {
            let mut shelf = self.shelf.borrow_mut();
            let Some(line) = shelf.line.clone() else {
                return;
            };
            (std::mem::take(&mut shelf.cards), line)
        };
        let same = |a: &Offer, b: &Offer| a.video.video_id == b.video.video_id;
        let (mut stay, go): (Vec<Card>, Vec<Card>) = before
            .into_iter()
            .partition(|card| offers.iter().any(|it| same(it, &card.offer)));
        for card in go {
            if card.slot.focus_child().is_some() {
                // Otherwise the focus looks for a place itself, and the page scrolls there.
                self.scroller.grab_focus();
            }
            card.slot.set_can_target(false);
            card.slot.go(false, |slot| {
                let slot = slot.clone();
                glib::idle_add_local_once(move || {
                    if let Some(line) = slot.parent().and_downcast::<gtk::Box>() {
                        line.remove(&slot);
                    }
                });
            });
        }
        let mut cards: Vec<Card> = Vec::with_capacity(offers.len());
        let mut comes = Vec::new();
        for offer in &offers {
            let known = stay.iter().position(|it| same(&it.offer, offer));
            let left = cards.last().map(|it| &it.slot);
            let card = match known.map(|place| stay.remove(place)) {
                Some(mut card) => {
                    if !card.offer.reads_like(offer) {
                        let (tile, picture, yes) = self.offer_card(offer, width);
                        card.slot.set_child(&tile);
                        (card.picture, card.yes) = (picture, yes);
                        self.want_picture(&card);
                    }
                    selected(&card.yes, offer.liked);
                    card.offer = offer.clone();
                    // One that is leaving still has its place between the others.
                    let mut there = card.slot.prev_sibling();
                    while let Some(gone) = there.take_if(|it| !it.can_target()) {
                        there = gone.prev_sibling();
                    }
                    if there.as_ref() != left.map(|it| it.upcast_ref()) {
                        line.reorder_child_after(&card.slot, left);
                    }
                    card
                }
                None => {
                    let card = self.slot_card(offer, width, false);
                    self.want_picture(&card);
                    line.insert_child_after(&card.slot, left);
                    comes.push(card.slot.clone());
                    card
                }
            };
            cards.push(card);
        }
        fit_height(&line, &cards);
        // At the end of the strip the place of the card that goes stays free until the next one comes:
        // without it the strip would be shorter for a moment, and everything in it would move.
        let strip = line
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>();
        if let Some(strip) = strip {
            let along = strip.hadjustment();
            let seen = (along.value() + along.page_size()).ceil() as i32;
            line.set_size_request(seen, line.height_request());
        }
        for slot in comes {
            slot.go(true, |_| {});
        }
        {
            let mut shelf = self.shelf.borrow_mut();
            shelf.drawn = (offers, width);
            shelf.cards = cards;
        }
        // A picture has a place only after the next layout.
        let weak = Rc::downgrade(self);
        let laid_out = Cell::new(false);
        self.scroller.add_tick_callback(move |scroller, _| {
            if !laid_out.replace(true) {
                return glib::ControlFlow::Continue;
            }
            if let Some(view) = weak.upgrade() {
                view.thumbnails.pump(scroller);
            }
            glib::ControlFlow::Break
        });
    }
    /// A new feed forgets every picture that was asked for, and the shelf stays above it.
    pub(super) fn want_shelf_pictures(&self) {
        for card in &self.shelf.borrow().cards {
            self.want_picture(card);
        }
    }
    fn want_picture(&self, card: &Card) {
        if let Some(url) = &card.offer.video.thumbnail_url {
            self.thumbnails.request(&card.picture, url);
        }
    }
    /// A card in a place that opens and closes. The gap to the next one is in it, and goes with it.
    fn slot_card(self: &Rc<Self>, offer: &Offer, width: i32, open: bool) -> Card {
        let (tile, picture, yes) = self.offer_card(offer, width);
        Card {
            offer: offer.clone(),
            slot: Fold::new(&tile, open),
            picture,
            yes,
        }
    }
    fn offer_card(
        self: &Rc<Self>,
        offer: &Offer,
        width: i32,
    ) -> (gtk::Box, gtk::Picture, gtk::Button) {
        let (video, about) = (&offer.video, &offer.suggestion);
        let tile = column(8);
        tile.add_css_class("yt-card");
        tile.add_css_class("yt-offer");
        tile.set_size_request(width, -1);
        tile.set_margin_end(12);
        // As wide as the others, however few there are: one that goes does not stretch the rest.
        tile.set_hexpand(false);
        let top = row(12);
        tile.append(&top);
        let thumb = gtk::Overlay::new();
        thumb.add_css_class("yt-thumb");
        thumb.set_overflow(gtk::Overflow::Hidden);
        thumb.set_size_request(
            if width < 400 { 112 } else { 144 },
            if width < 400 { 63 } else { 81 },
        );
        thumb.set_valign(gtk::Align::Start);
        let fallback = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
        fallback.set_pixel_size(22);
        thumb.set_child(Some(&fallback));
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        thumb.add_overlay(&picture);
        if let Some(seconds) = video.duration_seconds {
            let l = label(&cards::duration(seconds), "yt-badge");
            l.set_halign(gtk::Align::End);
            l.set_valign(gtk::Align::End);
            thumb.add_overlay(&l);
        }
        if let Some(url) = &video.thumbnail_url {
            self.thumbnails.show_loaded(&picture, url);
        }
        top.append(&thumb);
        let meta = column(4);
        meta.set_hexpand(true);
        top.append(&meta);
        let line = |text: &str, class: &str, lines: i32| {
            let l = label(text, class);
            clip(&l);
            l.set_wrap(true);
            l.set_wrap_mode(pango::WrapMode::WordChar);
            l.set_lines(lines);
            l.set_max_width_chars(1);
            l.set_tooltip_text(Some(text));
            l
        };
        meta.append(&line(&video.title, "yt-title", 2));
        if let Some(author) = &video.channel_name {
            meta.append(&line(author, "yt-note", 1));
        }
        if let Some(goal) = &about.goal {
            let goal = match about.step {
                Some(step) => format!("{goal} · {step}"),
                None => goal.clone(),
            };
            let goal = line(&goal, "yt-why", 1);
            goal.set_hexpand(false);
            goal.set_width_chars(-1);
            goal.set_max_width_chars(34);
            goal.set_halign(gtk::Align::Start);
            meta.append(&goal);
        }
        tile.append(&line(&about.reason, "yt-note", 2));
        if let Some(learn) = &about.learn {
            tile.append(&line(learn, "yt-byline", 2));
        }
        let actions = row(4);
        actions.add_css_class("yt-actions");
        actions.set_vexpand(true);
        actions.set_valign(gtk::Align::End);
        tile.append(&actions);
        let opened = video.clone();
        let play = self.action("▶  Play", "Play", move |view| view.open(&opened));
        play.add_css_class("yt-play");
        actions.append(&play);
        let id = video.video_id.clone();
        let yes = self.action("Yes", "Good suggestion", move |view| {
            let liked = {
                let shelf = view.shelf.borrow();
                let mut cards = shelf.cards.iter();
                cards.any(|it| it.offer.video.video_id == id && it.offer.liked)
            };
            view.vote(&id, if liked { Vote::Clear } else { Vote::Yes });
        });
        selected(&yes, offer.liked);
        actions.append(&yes);
        for (name, tip, vote) in [
            ("No", "Not for me: do not suggest it again", Vote::No),
            (
                "Already know",
                "I know this already: do not suggest it again",
                Vote::Known,
            ),
        ] {
            let id = video.video_id.clone();
            actions.append(&self.action(name, tip, move |view| view.vote(&id, vote)));
        }
        (tile, picture, yes)
    }
}

/// The strip asks for the height of its cards as if no line in them were broken. It only grows: the
/// feed below does not move because of one card.
fn fit_height(line: &gtk::Box, cards: &[Card]) {
    let tiles = cards.iter().filter_map(|card| card.slot.first_child());
    let height = tiles.map(|tile| {
        let (least, ..) = tile.measure(gtk::Orientation::Horizontal, -1);
        tile.measure(gtk::Orientation::Vertical, least).1
    });
    let height = height.max().unwrap_or(-1).max(line.height_request());
    line.set_size_request(-1, height);
}

/// Where the player gets the picture of any video of the page.
fn picture_of(id: &str) -> Option<String> {
    (!cfg!(test)).then(|| format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"))
}

/// Settings → Integration: the address and the key of the service, and what goes there.
pub(crate) fn settings_section(
    player: &Rc<RefCell<PlayerState>>,
    toast: &Rc<StatusToast>,
) -> gtk::Box {
    let section = crate::settings_section("Video suggestions");
    let note = |text: &str| {
        let note = label(text, "okp-update-status");
        note.set_width_chars(1);
        note.set_max_width_chars(58);
        note.set_wrap(true);
        note
    };
    section.append(&note(
        "A service of your own can suggest videos for the «Next step» shelf on the YouTube page. It gets your answers to its suggestions (Yes, No, Already know) and which of them you watched to the end. It gets nothing else of what you watch, and nothing in a private session.",
    ));
    let directory = settings_directory(&player.borrow());
    let saved = directory.as_deref().and_then(Service::load);
    let field = |name: &str, entry: &gtk::Widget| {
        let line = row(12);
        line.add_css_class("okp-settings-row");
        let title = label(name, "okp-info-label");
        title.set_width_chars(14);
        line.append(&title);
        entry.add_css_class("okp-settings-entry");
        entry.set_hexpand(true);
        line.append(entry);
        section.append(&line);
    };
    let address = gtk::Entry::new();
    address.set_placeholder_text(Some("https://suggestions.example.com"));
    field("Service URL", address.upcast_ref());
    let key = gtk::PasswordEntry::new();
    field("Service key", key.upcast_ref());
    let status = note("");
    section.append(&status);
    let shows = row(10);
    shows.add_css_class("okp-settings-switch-row");
    let title = label("Show suggestions", "okp-info-label");
    title.set_hexpand(true);
    shows.append(&title);
    let on = saved.as_ref().is_some_and(|it| it.on);
    let switch = crate::settings_switch_button(on, "Show suggestions");
    shows.append(&switch);
    section.append(&shows);
    let actions = row(8);
    actions.add_css_class("okp-settings-action-row");
    actions.set_halign(gtk::Align::End);
    let button = |name: &str| {
        let button = gtk::Button::with_label(name);
        button.add_css_class("okp-settings-button");
        actions.append(&button);
        button
    };
    let (remove, save) = (button("Remove"), button("Save and Check"));
    section.append(&actions);

    let show: Rc<dyn Fn(&str)> = {
        let (address, key, switch) = (address.clone(), key.clone(), switch.clone());
        let (remove, status, directory) = (remove.clone(), status.clone(), directory.clone());
        Rc::new(move |message: &str| {
            let saved = directory.as_deref().and_then(Service::load);
            address.set_text(saved.as_ref().map_or("", |it| &it.address));
            key.set_text("");
            let has_key = saved.as_ref().is_some_and(|it| !it.key.is_empty());
            let hint = if has_key {
                "Saved (type to replace)"
            } else {
                "Optional"
            };
            key.set_property("placeholder-text", hint);
            switch.set_sensitive(saved.is_some());
            remove.set_sensitive(saved.is_some());
            crate::set_settings_switch_active(&switch, saved.as_ref().is_some_and(|it| it.on));
            status.set_text(message);
            status.set_visible(!message.is_empty());
        })
    };
    show("");
    let changed: Rc<dyn Fn()> = {
        let player = Rc::clone(player);
        Rc::new(move || {
            let view = player.borrow().youtube.upgrade();
            if let Some(view) = view {
                view.suggestions_changed();
            }
        })
    };
    let store = {
        let (directory, toast) = (directory.clone(), Rc::clone(toast));
        move |service: &Service| {
            let saved = directory
                .as_deref()
                .is_some_and(|it| service.save(it).is_ok());
            if !saved {
                toast.show("Could not save the settings");
            }
            saved
        }
    };
    {
        let (directory, show, changed, store) = (
            directory.clone(),
            Rc::clone(&show),
            Rc::clone(&changed),
            store.clone(),
        );
        switch.connect_clicked(move |button| {
            let Some(mut service) = directory.as_deref().and_then(Service::load) else {
                return;
            };
            service.on = !button.has_css_class("is-active");
            if store(&service) {
                changed();
            }
            show("");
        });
    }
    {
        let (directory, show, changed) = (directory.clone(), Rc::clone(&show), Rc::clone(&changed));
        let toast = Rc::clone(toast);
        remove.connect_clicked(move |_| {
            let removed = directory
                .as_deref()
                .is_some_and(|it| Service::remove(it).is_ok());
            if !removed {
                toast.show("Could not save the settings");
            }
            changed();
            show("");
        });
    }
    save.connect_clicked(move |save| {
        let checked = match suggestions::checked_address(&address.text()) {
            Ok(checked) => checked,
            Err(problem) => {
                status.set_text(problem);
                status.set_visible(true);
                return;
            }
        };
        let before = directory.as_deref().and_then(Service::load);
        let typed = key.text().trim().to_owned();
        let same = before.as_ref().filter(|it| it.address == checked);
        let service = Service {
            // The key of one service does not go to another.
            key: if typed.is_empty() {
                same.map_or_else(String::new, |it| it.key.clone())
            } else {
                typed
            },
            address: checked,
            on: true,
        };
        if !store(&service) {
            return;
        }
        show("Checking…");
        changed();
        save.set_sensitive(false);
        let (show, save) = (Rc::clone(&show), save.downgrade());
        glib::spawn_future_local(async move {
            let reply = gtk::gio::spawn_blocking(move || suggestions::ask(&service, &[])).await;
            let Some(save) = save.upgrade() else {
                return;
            };
            save.set_sensitive(true);
            show(&match reply.ok().flatten() {
                Some(it) if it.suggestions.len() == 1 => "Connected: 1 suggestion".to_owned(),
                Some(it) => format!("Connected: {} suggestions", it.suggestions.len()),
                None => {
                    "Saved, but the service gave no suggestions. Check the address and the key."
                        .to_owned()
                }
            });
        });
    });
    section
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{descendants_with_class, on_gtk_thread, settle_main_loop};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::Mutex;

    /// Answers every question with the same reply, and remembers what it was asked.
    struct Answers {
        address: String,
        asked: Arc<Mutex<Vec<String>>>,
    }
    fn answers(reply: &str) -> Answers {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (reply, log) = (reply.to_owned(), Arc::clone(&asked));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut length, mut line) = (String::new(), 0, String::new());
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    if first.is_empty() {
                        first = line.split(' ').nth(1).unwrap().to_owned();
                    }
                    if let Some(it) = line.to_lowercase().strip_prefix("content-length:") {
                        length = it.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let reply = if first == "/feedback" {
                    r#"{"v":1,"saved":true}"#.to_owned()
                } else {
                    filled(&reply, &log.lock().unwrap(), &body)
                };
                log.lock().unwrap().push(format!("{first} {body}"));
                let length = reply.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{reply}"
                );
            }
        });
        Answers { address, asked }
    }
    /// `reply` without what was voted away or watched by now.
    fn filled(reply: &str, asked: &[String], now: &str) -> String {
        let Ok(mut all) = serde_json::from_str::<serde_json::Value>(reply) else {
            return reply.to_owned();
        };
        if let Some(items) = all["items"].as_array_mut() {
            items.retain(|it| {
                let id = it["id"].as_str().unwrap();
                let mut votes = asked.iter().rev().filter(|it| it.starts_with("/feedback"));
                let vote = votes.find(|it| it.contains(id));
                let away = vote.is_some_and(|it| it.contains("\"no\"") || it.contains("\"known\""));
                !away && !now.contains(id)
            });
            items.truncate(3);
        }
        all.to_string()
    }
    const THREE: &str = r#"{"v":1,"items":[
        {"id":"offer000001","score":90,"reason":"Comes next, because the first part of it went well and the second one is still to be done before the week is over","title":"First lesson","author":"A teacher","goal":"Knots","step":1,"learn":"Tie a bowline","seconds":615},
        {"id":"offer000002","score":80,"reason":"Then this","title":"Second lesson"},
        {"id":"offer000003","score":70,"reason":"It has no title"}]}"#;
    /// The same, with one more that waits for a free place.
    const FOUR: &str = r#"{"v":1,"items":[
        {"id":"offer000001","score":90,"reason":"Comes next","title":"First lesson"},
        {"id":"offer000002","score":80,"reason":"Then this","title":"Second lesson"},
        {"id":"offer000004","score":70,"reason":"And this","title":"Third lesson"},
        {"id":"offer000005","score":60,"reason":"Later","title":"Fourth lesson"}]}"#;

    struct Page {
        surface: EmptySurface,
        state: Rc<RefCell<PlayerState>>,
        window: gtk::ApplicationWindow,
        toast: Rc<StatusToast>,
        folder: tempfile::TempDir,
    }
    impl Page {
        fn with(service: Option<Service>) -> Self {
            let page = Self::closed(service);
            page.surface.show_youtube();
            settle_main_loop(40);
            page
        }
        /// The window is there, and the YouTube page was not opened yet.
        fn closed(service: Option<Service>) -> Self {
            let folder = tempfile::tempdir().unwrap();
            if let Some(service) = service {
                service.save(folder.path()).unwrap();
            }
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(folder.path().join("settings.json")),
                ..PlayerState::default()
            }));
            let window = gtk::ApplicationWindow::builder()
                .default_width(1050)
                .default_height(640)
                .build();
            let toast = Rc::new(StatusToast::new());
            let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
            let videos = (0..3).map(|i| FeedVideo {
                video_id: format!("video{i:06}"),
                title: format!("Episode {i}"),
                ..FeedVideo::default()
            });
            let page = okp_core::youtube_browse::BrowsePage {
                videos: videos.collect(),
                ..Default::default()
            };
            surface
                .youtube
                .data
                .borrow_mut()
                .page(Some(&FeedKey::Subscriptions), &page, true);
            window.set_child(Some(surface.widget()));
            window.present();
            Self {
                surface,
                state,
                window,
                toast,
                folder,
            }
        }
        fn view(&self) -> &Rc<YoutubeView> {
            &self.surface.youtube
        }
        /// The titles on the shelf, once they are `wanted` or a while has gone by.
        fn titles(&self, wanted: &[&str]) -> Vec<String> {
            let until = Instant::now() + Duration::from_secs(8);
            loop {
                let shelf = &self.view().shelf_box;
                let cards = if shelf.is_visible() {
                    descendants_with_class(shelf.upcast_ref(), "yt-offer")
                } else {
                    Vec::new()
                };
                let title = |card: &gtk::Widget| {
                    let title = descendants_with_class(card, "yt-title").remove(0);
                    title.downcast::<gtk::Label>().unwrap().text().to_string()
                };
                let titles: Vec<_> = cards.iter().map(title).collect();
                if titles == wanted || Instant::now() > until {
                    return titles;
                }
                settle_main_loop(3);
            }
        }
        fn press(&self, card: usize, name: &str) {
            let cards = descendants_with_class(self.view().shelf_box.upcast_ref(), "yt-offer");
            let buttons = descendants_with_class(&cards[card], "yt-button");
            let button = buttons
                .into_iter()
                .filter_map(|it| it.downcast::<gtk::Button>().ok())
                .find(|it| it.label().as_deref() == Some(name))
                .unwrap_or_else(|| panic!("no {name}"));
            button.emit_clicked();
        }
        fn feed(&self) -> Vec<String> {
            let cards = self.view().cards.borrow();
            cards.iter().map(|(_, it)| it.video_id.clone()).collect()
        }
        fn votes(&self) -> Votes {
            let data = self.view().data.borrow();
            Votes::load(data.store.user_state_path().parent().unwrap())
        }
    }
    fn service(answers: &Answers) -> Option<Service> {
        Some(Service {
            address: answers.address.clone(),
            key: String::new(),
            on: true,
        })
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_shelf_shows_what_the_service_suggests_and_takes_the_word_of_the_viewer() {
        on_gtk_thread(|| {
            let there = answers(THREE);
            let page = Page::with(service(&there));
            let both = ["First lesson", "Second lesson"];
            assert_eq!(page.titles(&both), both, "one without a title is not shown");
            assert_eq!(page.feed().len(), 3, "For Me is below it");
            let strip =
                descendants_with_class(page.view().shelf_box.upcast_ref(), "yt-shelf-strip");
            let cards = descendants_with_class(&strip[0], "yt-offer");
            for card in cards {
                let place = card.compute_bounds(&strip[0]).unwrap();
                let end = place.y() + place.height();
                assert!(
                    end <= strip[0].height() as f32,
                    "the buttons are not cut off: {end}"
                );
            }
            page.press(0, "Yes");
            assert_eq!(page.votes().of("offer000001"), Some(Vote::Yes), "at once");
            page.press(0, "No");
            assert_eq!(page.titles(&both[1..]), both[1..]);
            page.toast.action.emit_clicked();
            assert_eq!(page.titles(&both), both, "Undo brings it back");
            page.press(1, "Already know");
            assert_eq!(page.titles(&both[..1]), both[..1]);
            assert_eq!(page.votes().of("offer000002"), Some(Vote::Known));
            let until = Instant::now() + Duration::from_secs(8);
            while !page.votes().untold().is_empty() && Instant::now() < until {
                settle_main_loop(3);
            }
            let asked = there.asked.lock().unwrap().clone();
            assert!(asked.contains(&r#"/recommend {"limit":20,"v":1}"#.to_owned()));
            let last = r#"/feedback {"id":"offer000002","v":1,"vote":"known"}"#;
            assert!(asked.contains(&last.to_owned()), "{asked:?}");
            // A word that the viewer hides counts here as in the feed, in either spelling.
            let hide = |hidden| TriageAction::HideKeyword {
                keyword: "first".into(),
                hidden,
            };
            page.view().apply(hide(true));
            assert_eq!(page.titles(&[]), [""; 0]);
            page.view().apply(hide(false));
            assert_eq!(page.titles(&both[..1]), both[..1]);
            // Watched to the end elsewhere, it leaves the shelf too.
            let watched = PlaylistItem::Url("https://www.youtube.com/watch?v=offer000001".into());
            page.view().progress(&watched, 99., 100., true);
            assert_eq!(page.titles(&[]), [""; 0]);
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn what_the_service_keeps_away_is_in_no_list_also_while_it_is_silent() {
        on_gtk_thread(|| {
            let feed_is = |page: &Page, wanted: &[&str]| {
                let until = Instant::now() + Duration::from_secs(8);
                while page.feed() != wanted && Instant::now() < until {
                    settle_main_loop(3);
                }
                assert_eq!(page.feed(), wanted);
            };
            let there = answers(r#"{"v":1,"items":[],"hidden":["video000001","no id"]}"#);
            let page = Page::with(service(&there));
            feed_is(&page, &["video000000", "video000002"]);
            // The next start of the player knows it before anybody is asked.
            let data = page.view().data.borrow();
            let again = Model::open(data.store.clone(), false);
            assert!(again.is_unwanted("video000001") && !again.is_unwanted("video000002"));
            drop(data);
            // One that says nothing of it takes nothing back, and without a service all are there.
            page.view().shelf.borrow_mut().service = None;
            let silent = answers(r#"{"v":1,"items":[]}"#);
            service(&silent).unwrap().save(page.folder.path()).unwrap();
            page.view().ask_anew();
            settle_main_loop(40);
            assert!(!silent.asked.lock().unwrap().is_empty());
            feed_is(&page, &["video000000", "video000002"]);
            Service::remove(page.folder.path()).unwrap();
            page.view().suggestions_changed();
            feed_is(&page, &["video000000", "video000001", "video000002"]);
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn an_answer_moves_one_card_and_leaves_the_others_as_they_are() {
        on_gtk_thread(|| {
            let there = answers(FOUR);
            let page = Page::with(service(&there));
            let first = ["First lesson", "Second lesson", "Third lesson"];
            assert_eq!(page.titles(&first), first);
            let shelf = page.view().shelf_box.clone();
            let cards = || descendants_with_class(shelf.upcast_ref(), "yt-offer");
            let strip = descendants_with_class(shelf.upcast_ref(), "yt-shelf-strip").remove(0);
            let along = strip
                .clone()
                .downcast::<gtk::ScrolledWindow>()
                .unwrap()
                .hadjustment();
            along.set_value(200.);
            settle_main_loop(3);
            let (before, height) = (cards(), strip.height());
            page.press(0, "Yes");
            settle_main_loop(3);
            assert_eq!(cards(), before, "Yes only marks its button");
            page.press(1, "No");
            let next = ["First lesson", "Third lesson", "Fourth lesson"];
            assert_eq!(page.titles(&next), next);
            settle_main_loop(40);
            let after = cards();
            assert_eq!(after[..2], [before[0].clone(), before[2].clone()]);
            assert_eq!(along.value(), 200., "the strip stays where it was");
            assert_eq!(strip.height(), height, "and so does the feed below");
            let widths: Vec<_> = after.iter().map(WidgetExt::width).collect();
            assert!(widths.iter().all(|it| *it == widths[0]), "{widths:?}");
            page.toast.action.emit_clicked();
            assert_eq!(page.titles(&first), first);
            assert_eq!(cards()[0], before[0]);
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_slow_frame_is_not_a_leap_of_the_cards() {
        on_gtk_thread(|| {
            let there = answers(FOUR);
            let page = Page::with(service(&there));
            let first = ["First lesson", "Second lesson", "Third lesson"];
            assert_eq!(page.titles(&first), first);
            let shelf = page.view().shelf_box.clone();
            let card = descendants_with_class(shelf.upcast_ref(), "yt-offer").remove(0);
            let slot = card.parent().unwrap();
            let whole = slot.width();
            page.press(0, "No");
            let widths = Rc::new(RefCell::new(vec![whole]));
            let seen = Rc::clone(&widths);
            slot.add_tick_callback(move |slot, _| {
                seen.borrow_mut().push(slot.width());
                if seen.borrow().len() == 5 {
                    std::thread::sleep(Duration::from_millis(300));
                }
                glib::ControlFlow::Continue
            });
            let next = ["Second lesson", "Third lesson", "Fourth lesson"];
            assert_eq!(page.titles(&next), next, "it comes to its end");
            let widths = widths.borrow();
            let leap = widths.windows(2).map(|it| it[0] - it[1]).max().unwrap();
            assert!(leap < whole / 5, "no frame is skipped: {widths:?}");
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn no_button_of_a_card_moves_the_shelf_or_the_feed() {
        on_gtk_thread(|| {
            let there = answers(FOUR);
            let page = Page::with(service(&there));
            let first = ["First lesson", "Second lesson", "Third lesson"];
            assert_eq!(page.titles(&first), first);
            let view = Rc::clone(page.view());
            let shelf = view.shelf_box.clone();
            let strip = descendants_with_class(shelf.upcast_ref(), "yt-shelf-strip").remove(0);
            let strip = strip.downcast::<gtk::ScrolledWindow>().unwrap();
            let along = strip.hadjustment();
            for end in [false, true] {
                let most = along.upper() - along.page_size();
                assert!(most > 100., "there is something to scroll: {most}");
                along.set_value(if end { most } else { 30. });
                settle_main_loop(5);
                let bounds = |it: &gtk::Widget| {
                    let it = it.compute_bounds(&page.window).unwrap();
                    [it.x(), it.y(), it.width(), it.height()]
                };
                let places = || {
                    let feed = bounds(view.feed.upcast_ref());
                    let strip = bounds(strip.upcast_ref());
                    (
                        strip,
                        feed,
                        along.value(),
                        view.scroller.vadjustment().value(),
                    )
                };
                let before = places();
                let buttons = || {
                    let cards = descendants_with_class(shelf.upcast_ref(), "yt-offer");
                    let buttons = descendants_with_class(&cards[1], "yt-button");
                    buttons.iter().map(bounds).collect::<Vec<_>>()
                };
                let still = |name: &str| {
                    for _ in 0..90 {
                        settle_main_loop(1);
                        assert_eq!(places(), before, "{name}, at the end: {end}");
                    }
                };
                let row = buttons();
                for name in ["Yes", "Yes"] {
                    page.press(1, name);
                    still(name);
                    assert_eq!(buttons(), row, "{name} moves no button");
                }
                for name in ["No", "Already know"] {
                    page.press(1, name);
                    still(name);
                    let next = ["First lesson", "Third lesson", "Fourth lesson"];
                    assert_eq!(page.titles(&next), next);
                    page.toast.action.emit_clicked();
                    still("Undo");
                    assert_eq!(page.titles(&first), first);
                }
            }
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn undo_returns_a_card_to_its_place_when_the_service_was_away_for_a_while() {
        on_gtk_thread(|| {
            let there = answers(FOUR);
            let page = Page::with(service(&there));
            let first = ["First lesson", "Second lesson", "Third lesson"];
            assert_eq!(page.titles(&first), first);
            page.press(0, "No");
            assert_eq!(page.titles(&first[1..]), first[1..]);
            page.press(0, "No");
            let next = ["Third lesson", "Fourth lesson"];
            assert_eq!(page.titles(&next), next, "the service has answered");
            page.toast.action.emit_clicked();
            let back = ["Second lesson", "Third lesson", "Fourth lesson"];
            assert_eq!(page.titles(&back), back);
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_shelf_is_there_when_the_page_opens() {
        on_gtk_thread(|| {
            let there = answers(THREE);
            let page = Page::closed(service(&there));
            page.view().prepare(1050);
            let both = ["First lesson", "Second lesson"];
            let until = Instant::now() + Duration::from_secs(8);
            while page.view().shelf.borrow().cards.is_empty() && Instant::now() < until {
                settle_main_loop(3);
            }
            page.surface.show_youtube();
            settle_main_loop(3);
            let (height, ..) = page
                .view()
                .shelf_box
                .measure(gtk::Orientation::Vertical, -1);
            assert!(height > 100);
            assert!(page.view().shelf_slot.height() >= height, "at once");
            assert_eq!(page.titles(&both), both);
            settle_main_loop(40);
            assert_eq!(
                there.asked.lock().unwrap().len(),
                1,
                "one question is enough"
            );
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_free_place_on_the_shelf_gets_another_video() {
        on_gtk_thread(|| {
            let there = answers(FOUR);
            let page = Page::with(service(&there));
            let titles = |names: [&'static str; 3]| names.map(|it| format!("{it} lesson"));
            let wait = |names: [&'static str; 3]| {
                let wanted = titles(names);
                let wanted: Vec<&str> = wanted.iter().map(String::as_str).collect();
                assert_eq!(page.titles(&wanted), wanted);
            };
            wait(["First", "Second", "Third"]);
            page.press(1, "No");
            wait(["First", "Third", "Fourth"]);
            page.toast.action.emit_clicked();
            wait(["First", "Second", "Third"]);
            let watched = PlaylistItem::Url("https://www.youtube.com/watch?v=offer000001".into());
            page.view().progress(&watched, 99., 100., true);
            wait(["Second", "Third", "Fourth"]);
            let asked = there.asked.lock().unwrap().clone();
            let last = r#"/recommend {"limit":20,"v":1,"watched":["offer000001"]}"#;
            assert!(asked.contains(&last.to_owned()), "{asked:?}");
            // It does not go on asking.
            settle_main_loop(60);
            let before = there.asked.lock().unwrap().len();
            settle_main_loop(60);
            assert_eq!(there.asked.lock().unwrap().len(), before);
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn without_a_good_answer_the_page_is_as_it_was() {
        on_gtk_thread(|| {
            let (nonsense, good) = (answers("<html>"), answers(THREE));
            let off = Service {
                on: false,
                ..service(&good).unwrap()
            };
            let gone = Service {
                address: "http://127.0.0.1:9".into(),
                key: String::new(),
                on: true,
            };
            let plain = Page::with(None);
            let feed = plain.feed();
            plain.window.close();
            for service in [Some(off), Some(gone), service(&nonsense)] {
                let page = Page::with(service);
                let since = Instant::now();
                while since.elapsed() < Duration::from_millis(1200) {
                    settle_main_loop(3);
                }
                assert!(!page.view().shelf_box.is_visible());
                assert_eq!(page.feed(), feed);
                assert!(!page.toast.widget().reveals_child(), "no message about it");
                page.window.close();
            }
            assert!(good.asked.lock().unwrap().is_empty(), "off is not asked");
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_private_session_has_no_shelf_and_tells_nothing() {
        on_gtk_thread(|| {
            let there = answers(THREE);
            let page = Page::with(service(&there));
            let both = ["First lesson", "Second lesson"];
            assert_eq!(page.titles(&both), both);
            set_private_session(&mut page.state.borrow_mut(), true);
            page.view().set_private(true);
            assert_eq!(page.titles(&[]), [""; 0]);
            let asked = there.asked.lock().unwrap().len();
            page.view().vote("offer000001", Vote::No);
            page.view().suggestions_changed();
            page.view().shown();
            settle_main_loop(60);
            assert_eq!(there.asked.lock().unwrap().len(), asked);
            assert!(page.votes().is_empty());
            set_private_session(&mut page.state.borrow_mut(), false);
            page.view().set_private(false);
            assert_eq!(page.titles(&both), both, "after it they are back");
            page.window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_settings_connect_the_service_and_take_it_away() {
        on_gtk_thread(|| {
            let there = answers(THREE);
            let page = Page::with(None);
            page.state.borrow_mut().youtube = Rc::downgrade(page.view());
            let section = settings_section(&page.state, &page.toast);
            let holder = gtk::Window::new();
            holder.set_child(Some(&section));
            holder.present();
            let button = |name: &str| {
                let buttons = descendants_with_class(section.upcast_ref(), "okp-settings-button");
                let mut buttons = buttons
                    .into_iter()
                    .filter_map(|it| it.downcast::<gtk::Button>().ok());
                buttons
                    .find(|it| it.label().as_deref() == Some(name))
                    .unwrap()
            };
            let address =
                crate::tests::find_descendant::<gtk::Entry>(section.upcast_ref()).unwrap();
            address.set_text("http://192.168.1.2");
            button("Save and Check").emit_clicked();
            assert_eq!(
                Service::load(page.folder.path()),
                None,
                "the key would be read on the way"
            );
            address.set_text(&there.address);
            button("Save and Check").emit_clicked();
            let both = ["First lesson", "Second lesson"];
            assert_eq!(page.titles(&both), both);
            assert!(Service::load(page.folder.path()).unwrap().on);
            button("Remove").emit_clicked();
            assert_eq!(Service::load(page.folder.path()), None);
            assert_eq!(page.titles(&[]), [""; 0]);
            holder.close();
            page.window.close();
        });
    }
}

//! The films and episodes of the connected library on Home: what can be continued, and in a rail
//! of their own the latest films and episodes. Rails change in place, keeping keyboard focus
//! while a video plays (#1531).

use super::*;
use crate::history_view::movie_placeholder;
use crate::jellyfin_view::{HomeMovieItem, HomeRecentKind};
use std::collections::HashMap;

const HOME_MOVIE_WIDTH: i32 = 150;
const HOME_MOVIE_HEIGHT: i32 = 225;

struct Card {
    movie: HomeMovieItem,
    texture: Option<gdk::Texture>,
    button: gtk::Button,
    /// Where a press starts the film: it moves on while the card stays.
    position: Rc<Cell<f64>>,
}

/// The library rails, under each other. The history of this computer has its own "Continue" above, so the
/// first one says where its films come from.
pub(crate) struct HomeRails {
    host: gtk::Box,
    to_continue: HomeRail,
    added: HomeRail,
    episodes: HomeRail,
}

impl HomeRails {
    /// Empty rails in `host`, which it shows once there is something in them.
    pub(crate) fn new(host: &gtk::Box, surface: &EmptySurface) -> Self {
        let to_continue = HomeRail::new(host, surface, "Continue from Jellyfin");
        let added = HomeRail::new(host, surface, "Recently added");
        let episodes = HomeRail::new(host, surface, "New episodes");
        Self {
            host: host.clone(),
            to_continue,
            added,
            episodes,
        }
    }

    pub(crate) fn stands_in(&self, host: &gtk::Box) -> bool {
        self.host == *host
    }

    pub(crate) fn update(
        &self,
        movies: &[HomeMovieItem],
        textures: &HashMap<String, gdk::Texture>,
    ) {
        let (episodes, others): (Vec<_>, Vec<_>) =
            movies.iter().partition(|movie| movie.recent_kind.is_some());
        let (begun, added): (Vec<_>, Vec<_>) =
            others.into_iter().partition(|movie| movie.continues);
        self.to_continue.update(&begun, textures);
        self.added.update(&added, textures);
        let episode_heading = if episodes
            .iter()
            .any(|movie| movie.recent_kind == Some(HomeRecentKind::Video))
        {
            "New episodes and videos"
        } else {
            "New episodes"
        };
        self.episodes.heading.set_text(episode_heading);
        self.episodes.update(&episodes, textures);
        // One way to the library is enough, beside the films when there are some.
        self.to_continue.all.set_visible(added.is_empty());
        self.episodes
            .all
            .set_visible(added.is_empty() && begun.is_empty());
        self.host.set_visible(!movies.is_empty());
    }
}

struct HomeRail {
    section: gtk::Box,
    heading: gtk::Label,
    all: gtk::Button,
    row: gtk::Box,
    cards: RefCell<Vec<Card>>,
    library: std::rc::Weak<jellyfin_view::LibrarySurface>,
}

impl HomeRail {
    fn new(host: &gtk::Box, surface: &EmptySurface, title: &str) -> Self {
        let section = gtk::Box::new(gtk::Orientation::Vertical, host.spacing());
        section.set_visible(false);
        host.append(&section);
        let heading_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let heading = gtk::Label::new(Some(title));
        heading.add_css_class("okp-home-section-title");
        heading.set_xalign(0.0);
        heading.set_hexpand(true);
        heading_row.append(&heading);
        let all = gtk::Button::with_label("Library");
        all.add_css_class("okp-home-section-link");
        all.set_has_frame(false);
        all.set_valign(gtk::Align::Center);
        {
            let surf = surface.clone();
            all.connect_clicked(move |_| {
                surf.library.open_collection("movies");
                surf.show_library();
            });
        }
        heading_row.append(&all);
        section.append(&heading_row);

        let rail = gtk::ScrolledWindow::new();
        rail.add_css_class("okp-home-movies-scroller");
        rail.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        rail.set_hexpand(true);
        rail.set_min_content_height(HOME_MOVIE_HEIGHT + 64);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        row.add_css_class("okp-home-movies-rail");
        row.set_margin_top(4);
        row.set_margin_bottom(8);
        rail.set_child(Some(&row));
        section.append(&rail);
        Self {
            section,
            heading,
            all,
            row,
            cards: RefCell::default(),
            library: Rc::downgrade(&surface.library),
        }
    }

    /// Show `movies`. The card of a film that stays is the same widget, with new content only
    /// when the film or its poster changed.
    fn update(&self, movies: &[&HomeMovieItem], textures: &HashMap<String, gdk::Texture>) {
        let mut old = self.cards.take();
        let mut cards: Vec<Card> = Vec::with_capacity(movies.len());
        for &movie in movies {
            let texture = movie
                .cover
                .as_ref()
                .and_then(|cover| textures.get(cover))
                .or_else(|| textures.get(&movie.id)) // a frame made here
                .cloned();
            let card = match old.iter().position(|card| card.movie.id == movie.id) {
                Some(at) => {
                    let mut card = old.remove(at);
                    if card.movie != *movie || card.texture != texture {
                        card.movie = movie.clone();
                        card.texture = texture;
                        card.fill();
                    }
                    card
                }
                None => {
                    let card = Card::new(movie, texture, self.library.clone());
                    self.row.append(&card.button);
                    card
                }
            };
            let before = cards.last().map(|card| card.button.clone());
            if card.button.prev_sibling() != before.clone().map(|button| button.upcast()) {
                self.row.reorder_child_after(&card.button, before.as_ref());
            }
            cards.push(card);
        }
        for gone in old {
            self.row.remove(&gone.button);
        }
        self.section.set_visible(!cards.is_empty());
        *self.cards.borrow_mut() = cards;
    }
}

impl Card {
    fn new(
        movie: &HomeMovieItem,
        texture: Option<gdk::Texture>,
        library: std::rc::Weak<jellyfin_view::LibrarySurface>,
    ) -> Self {
        let button = gtk::Button::new();
        button.add_css_class("okp-recent-card");
        button.add_css_class("okp-home-movie-card");
        button.set_has_frame(false);
        button.set_size_request(HOME_MOVIE_WIDTH, -1);
        button.set_halign(gtk::Align::Start);
        button.set_hexpand(false);
        button.set_valign(gtk::Align::Start);
        let position = Rc::new(Cell::new(0.0));
        {
            let id = movie.id.clone();
            let position = Rc::clone(&position);
            button.connect_clicked(move |_| {
                if let Some(library) = library.upgrade() {
                    library.play_home_movie(id.clone(), position.get());
                }
            });
        }
        let card = Self {
            movie: movie.clone(),
            texture,
            button,
            position,
        };
        card.fill();
        card
    }

    fn fill(&self) {
        self.position.set(self.movie.position.unwrap_or(0.0));
        self.button
            .set_child(Some(&card_content(&self.movie, self.texture.as_ref())));
        self.button.set_tooltip_text(Some(&self.movie.title));
    }
}

fn card_content(movie: &HomeMovieItem, texture: Option<&gdk::Texture>) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_size_request(HOME_MOVIE_WIDTH, -1);
    content.set_halign(gtk::Align::Start);

    let frame = gtk::Overlay::new();
    frame.set_size_request(HOME_MOVIE_WIDTH, HOME_MOVIE_HEIGHT);
    frame.set_halign(gtk::Align::Start);
    frame.set_hexpand(false);
    frame.set_overflow(gtk::Overflow::Hidden);

    frame.add_css_class("okp-library-cover");
    frame.set_child(Some(&movie_placeholder()));

    if let Some(tex) = texture {
        let pic = gtk::Picture::for_paintable(tex);
        pic.add_css_class("okp-home-movie-picture");
        pic.set_size_request(HOME_MOVIE_WIDTH, HOME_MOVIE_HEIGHT);
        pic.set_can_shrink(true);
        pic.set_content_fit(gtk::ContentFit::Cover);
        frame.add_overlay(&pic);
        frame.set_measure_overlay(&pic, false);
    }

    if let (Some(pos), Some(dur)) = (movie.position, movie.duration)
        && dur > 0.0
        && pos > 1.0
    {
        let frac = pos / dur;
        if (0.01..0.96).contains(&frac) {
            let vignette = gtk::Box::new(gtk::Orientation::Vertical, 0);
            vignette.add_css_class("okp-poster-bottom-vignette");
            vignette.set_hexpand(true);
            vignette.set_vexpand(true);
            vignette.set_can_target(false);
            frame.add_overlay(&vignette);
            frame.set_measure_overlay(&vignette, false);

            let prog = gtk::ProgressBar::new();
            prog.add_css_class("okp-recent-progress");
            prog.set_size_request(HOME_MOVIE_WIDTH - 12, -1);
            prog.set_fraction(frac.clamp(0.02, 0.96));
            prog.set_valign(gtk::Align::End);
            prog.set_halign(gtk::Align::Fill);
            prog.set_margin_start(6);
            prog.set_margin_end(6);
            prog.set_margin_bottom(6);
            frame.add_overlay(&prog);
        }
    }
    content.append(&frame);

    let title = gtk::Label::new(Some(&movie.title));
    title.add_css_class("okp-recent-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_max_width_chars(1);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&title);

    let mut meta_parts = Vec::new();
    if let Some(episode) = &movie.episode {
        meta_parts.push(episode.clone());
    } else if let Some(year) = movie.year {
        meta_parts.push(year.to_string());
    }
    if let Some(dur) = movie.duration
        && dur > 0.0
    {
        meta_parts.push(okp_core::recents_shelf::runtime_label(dur));
    }
    let meta = gtk::Label::new(Some(&meta_parts.join(" · ")));
    meta.add_css_class("okp-recent-location");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&meta);
    content
}

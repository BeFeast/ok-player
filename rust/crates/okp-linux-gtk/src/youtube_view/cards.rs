use super::*;

fn duration(s: u32) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
fn reason(card: &RankedVideo) -> String {
    card.label()
}

impl YoutubeView {
    pub(super) fn render_feed(self: &Rc<Self>) {
        let m = self.data.borrow();
        let p = &m.prefs;
        let text = self.search.text();
        let result = m.query(m.feed.clone(), (!text.is_empty()).then(|| text.into()));
        let grid = p.view_mode == ViewMode::Grid;
        let cols = if grid {
            grid_columns(self.pane_width())
        } else {
            1
        };
        let total = result.items.len() + result.live.len();
        let anchor = self
            .cards
            .borrow()
            .get(self.cursor.borrow().index)
            .map(|(_, v)| v.video_id.clone());
        self.thumbnails.reset_targets();
        self.cards.borrow_mut().clear();
        clear(&self.feed);
        if total == 0 {
            let empty = column(6);
            empty.add_css_class("yt-empty");
            let (title, hint) = if self.busy.get() {
                ("Loading videos…", "")
            } else if !m.signed && matches!(m.feed, FeedKind::ForMe | FeedKind::AllSubscriptions) {
                ("Discover videos", "Enter a topic above to search YouTube.")
            } else if matches!(m.feed, FeedKind::Group(_)) {
                (
                    "No matching videos",
                    "Assign channels from a video’s ⋯ menu.",
                )
            } else {
                (
                    "No matching videos",
                    "Try another filter or refresh the feed.",
                )
            };
            for (s, class) in [(title, "yt-title"), (hint, "yt-note")] {
                let l = label(s, class);
                l.set_halign(gtk::Align::Center);
                l.set_wrap(true);
                empty.append(&l);
            }
            self.feed.append(&empty);
        }
        let mut remaining = self.limit.get();
        for (section, cards) in [("", &result.items), ("Live & Premieres", &result.live)] {
            if remaining == 0 || cards.is_empty() {
                continue;
            }
            if !section.is_empty() {
                self.feed.append(&label(section, "yt-title"));
            }
            let layout = gtk::Grid::builder()
                .column_homogeneous(true)
                .column_spacing(12)
                .row_spacing(10)
                .hexpand(true)
                .build();
            self.feed.append(&layout);
            if grid && cards.len() < cols as usize {
                layout.attach(&row(0), cols - 1, 0, 1, 1);
            }
            for (i, card) in cards.iter().take(remaining).enumerate() {
                let index = self.cards.borrow().len();
                let tile = self.card(card, index, &m, grid);
                layout.attach(&tile, i as i32 % cols, i as i32 / cols, 1, 1);
                self.cards.borrow_mut().push((tile, card.item.clone()));
            }
            remaining = remaining.saturating_sub(cards.len());
        }
        let shown = self.cards.borrow().len();
        if total > shown {
            self.feed.append(&self.action("Show more", "", |v| {
                v.limit.set(v.limit.get() + BATCH);
                v.render_feed();
            }));
        } else if let Some(key) = m.key()
            && let Some(token) = m
                .cache
                .feed(&key)
                .and_then(|feed| feed.continuation.clone())
        {
            let b = self.action("Load more", "", move |v| {
                v.limit.set(v.limit.get() + BATCH);
                v.fetch(Some(key.clone()), Some(token.clone()));
            });
            b.set_sensitive(!self.busy.get());
            self.feed.append(&b);
        }
        if let Some(id) = anchor
            && let Some(i) = self
                .cards
                .borrow()
                .iter()
                .position(|(_, v)| v.video_id == id)
        {
            self.cursor.borrow_mut().index = i;
        }
        self.cursor.borrow_mut().step(0, shown);
        self.highlight(false);
        self.restore();
    }
    pub(super) fn highlight(&self, reveal: bool) {
        let index = self.cursor.borrow().index;
        for (i, (tile, _)) in self.cards.borrow().iter().enumerate() {
            selected(tile, index == i);
            if index == i
                && reveal
                && let Some(rect) = tile.compute_bounds(&self.feed)
            {
                let adj = self.scroller.vadjustment();
                adj.clamp_page(
                    f64::from(rect.y()),
                    f64::from(rect.y() + rect.height()) + 20.,
                );
            }
        }
    }
    fn thumb(self: &Rc<Self>, card: &RankedVideo, grid: bool) -> gtk::AspectFrame {
        let v = &card.item;
        let frame = gtk::AspectFrame::new(0.5, 0.5, 16. / 9., false);
        frame.set_valign(gtk::Align::Center);
        if grid {
            frame.set_hexpand(true);
            let cols = grid_columns(self.pane_width());
            let width = (self.pane_width() - 36 - 12 * (cols - 1)) / cols - 22;
            frame.set_height_request((width * 9 + 8) / 16);
        } else {
            frame.set_size_request(160, 90);
            frame.set_hexpand(false);
        }
        let overlay = gtk::Overlay::new();
        overlay.add_css_class("yt-thumb");
        overlay.set_overflow(gtk::Overflow::Hidden);
        let fallback = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
        fallback.set_pixel_size(22);
        overlay.set_child(Some(&fallback));
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        overlay.add_overlay(&picture);
        if let Some(url) = &v.thumbnail_url {
            self.thumbnails.request(&picture, url);
        }
        let badge = |text: &str, align| {
            let l = label(text, "yt-badge");
            l.set_halign(align);
            l.set_valign(gtk::Align::End);
            overlay.add_overlay(&l);
        };
        if let Some(s) = v.duration_seconds {
            badge(&duration(s), gtk::Align::End);
        }
        if v.is_live {
            badge("LIVE", gtk::Align::Start);
        } else if v.is_upcoming_premiere {
            badge("PREMIERE", gtk::Align::Start);
        } else if v.is_short {
            badge("SHORT", gtk::Align::Start);
        }
        if let WatchStatus::InProgress { percent } = card.status {
            let progress = gtk::ProgressBar::new();
            progress.set_fraction(f64::from(percent.min(100)) / 100.);
            progress.set_valign(gtk::Align::End);
            overlay.add_overlay(&progress);
        }
        frame.set_child(Some(&overlay));
        frame
    }
    fn card(self: &Rc<Self>, card: &RankedVideo, index: usize, m: &Model, grid: bool) -> gtk::Box {
        let v = &card.item;
        let state = m.manager.state();
        let narrow = self.pane_width() < 580;
        let stacked = grid || narrow;
        let tile = if stacked { column(8) } else { row(14) };
        tile.add_css_class("yt-card");
        tile.set_cursor_from_name(Some("pointer"));
        tile.set_hexpand(true);
        let click = gtk::GestureClick::new();
        click.set_button(1);
        let weak = Rc::downgrade(self);
        click.connect_released(move |gesture, n, x, y| {
            let Some(widget) = gesture.widget() else {
                return;
            };
            if n != 1 {
                return;
            }
            let mut target = widget.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(w) = target {
                if w.is::<gtk::Button>() || w.is::<gtk::MenuButton>() {
                    return;
                }
                if w == widget {
                    break;
                }
                target = w.parent();
            }
            if let Some(view) = weak.upgrade() {
                view.cursor.borrow_mut().index = index;
                view.highlight(false);
                view.dispatch(Action::Play);
            }
        });
        tile.add_controller(click);
        let top = if narrow && !grid {
            let top = row(10);
            tile.append(&top);
            top
        } else {
            tile.clone()
        };
        let thumb = self.thumb(card, grid);
        if !grid {
            let holder = column(0);
            holder.set_valign(gtk::Align::Center);
            holder.append(&thumb);
            top.append(&holder);
        } else {
            top.append(&thumb);
        }
        let meta = column(4);
        if grid {
            meta.set_vexpand(true);
        }
        meta.set_hexpand(true);
        meta.set_valign(if grid {
            gtk::Align::Start
        } else {
            gtk::Align::Center
        });
        top.append(&meta);
        let title = label(&v.title, "yt-title");
        clip(&title);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrInt::new_insert_hyphens(false));
        title.set_attributes(Some(&attributes));
        title.set_tooltip_text(Some(&v.title));
        meta.append(&title);
        let info = row(6);
        if let Some(id) = v.channel_id.clone() {
            let name = v.channel_name.as_deref().unwrap_or("Channel");
            let b = self.action("", name, move |view| {
                view.navigate(FeedKind::Channel(id.clone()))
            });
            let l = label(name, "yt-byline");
            l.set_max_width_chars(if grid { 20 } else { 30 });
            l.set_ellipsize(pango::EllipsizeMode::End);
            b.set_child(Some(&l));
            b.add_css_class("yt-channel");
            b.set_halign(gtk::Align::Start);
            info.append(&b);
        }
        let details = [v.published_text.as_deref(), v.view_count_text.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("  ·  ");
        let detail = label(&details, "yt-note");
        clip(&detail);
        if !stacked {
            detail.set_hexpand(false);
            detail.set_max_width_chars(38);
        }
        detail.set_tooltip_text(Some(&details));
        if narrow && !grid {
            meta.append(&info);
            meta.append(&detail);
        } else {
            info.append(&detail);
            meta.append(&info);
        }
        if show_reason(m) {
            let why = reason(card);
            let compact;
            let display = if narrow && !grid {
                compact = why.split(" · ").take(2).collect::<Vec<_>>().join(" · ");
                &compact
            } else {
                &why
            };
            let l = label(display, "yt-why");
            l.set_tooltip_text(Some(&why));
            l.set_ellipsize(pango::EllipsizeMode::End);
            l.set_halign(gtk::Align::Start);
            if stacked || self.pane_width() < 850 {
                meta.append(&l);
            } else {
                info.append(&l);
            }
        }
        let actions = row(4);
        actions.add_css_class("yt-actions");
        if stacked {
            tile.append(&actions);
        } else {
            meta.append(&actions);
        }
        let compact = stacked || self.pane_width() < 770;
        let starred = state.is_favorite(&v.video_id);
        let taste = state
            .taste(&TasteTarget::Video(v.video_id.clone()))
            .map(|s| s.polarity);
        for (action, full, short, tip, active) in [
            (Action::Play, "▶  Play", "▶", "Play  Enter", false),
            (
                Action::Queue,
                "+ Up Next",
                "+ Next",
                "Add to Up Next  Q",
                false,
            ),
            (
                Action::Later,
                "Later",
                "Later",
                "Watch Later  L",
                state.is_watch_later(&v.video_id),
            ),
            (
                Action::Viewed,
                "Viewed",
                "✓",
                "Mark viewed  M",
                card.status == WatchStatus::Viewed,
            ),
            (
                Action::Star,
                if starred { "★" } else { "☆" },
                if starred { "★" } else { "☆" },
                "Favorite  S",
                starred,
            ),
            (
                Action::More,
                "👍 More",
                "+",
                "More like this  +",
                taste == Some(TastePolarity::More),
            ),
            (
                Action::Less,
                "👎 Less",
                "−",
                "Less like this  −",
                taste == Some(TastePolarity::Less),
            ),
        ] {
            let b = self.action(if compact { short } else { full }, tip, move |view| {
                view.cursor.borrow_mut().index = index;
                view.highlight(false);
                view.dispatch(action);
            });
            if action == Action::Play {
                b.add_css_class("yt-play");
            }
            b.set_sensitive(m.writable() || matches!(action, Action::Play | Action::Queue));
            selected(&b, active);
            actions.append(&b);
        }
        let (more, body) = menu("⋯", "Video and channel options");
        if let Some(id) = v.channel_id.clone() {
            let name = v
                .channel_name
                .clone()
                .unwrap_or_else(|| m.channel_name(&id));
            let assign_id = id.clone();
            let assign_name = name.clone();
            let assign = self.action("Assign channel to group…", "", move |v| {
                v.assign(assign_id.clone(), assign_name.clone())
            });
            assign.set_sensitive(m.writable());
            body.append(&assign);
            let pinned = state.channel(&id).is_some_and(|p| p.pinned_favorite);
            let muted = state.is_muted(&id);
            for (title, action) in [
                (
                    if pinned {
                        "Unpin channel"
                    } else {
                        "Pin channel"
                    },
                    TriageAction::PinChannel {
                        channel_id: id.clone(),
                        name: name.clone(),
                        pinned: !pinned,
                    },
                ),
                (
                    if muted {
                        "Show channel"
                    } else {
                        "Hide channel"
                    },
                    TriageAction::MuteChannel {
                        channel_id: id.clone(),
                        name,
                        muted: !muted,
                    },
                ),
            ] {
                let b = self.action(title, "", move |v| v.apply(action.clone()));
                b.set_sensitive(m.writable());
                body.append(&b);
            }
            body.append(&self.action("Open channel videos", "", move |v| {
                v.navigate(FeedKind::Channel(id.clone()))
            }));
        }
        let hide = self.action("Hide video", "H", move |v| {
            v.cursor.borrow_mut().index = index;
            v.dispatch(Action::Hide);
        });
        hide.set_sensitive(m.writable());
        body.append(&hide);
        let keyword = self.action("Hide keyword…", "", Self::keyword);
        keyword.set_sensitive(m.writable());
        body.append(&keyword);
        let url = v.watch_url();
        body.append(&self.action("Copy link", "", move |v| {
            v.page.clipboard().set_text(&url);
            v.toast.show("Link copied");
        }));
        actions.append(&more);
        tile
    }
}

fn show_reason(m: &Model) -> bool {
    m.prefs.sort_mode == SortMode::ForMe || m.feed == FeedKind::ForMe
}

pub(super) fn grid_columns(width: i32) -> i32 {
    ((width - 24) / 318).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reason_pill_shows_the_rankers_two_leading_explanations() {
        let card = RankedVideo {
            item: FeedVideo::default(),
            score: 81,
            status: WatchStatus::Unwatched,
            reasons: vec![
                RankReason::ChannelCompletion {
                    completed: 4,
                    watched: 5,
                    points: 16,
                },
                RankReason::GroupBoost {
                    group: "News".into(),
                    points: 8,
                },
                RankReason::Rewatch { points: 6 },
            ],
        };
        assert_eq!(reason(&card), "For Me 81 · Watched 4/5 · News ↑");
        assert_eq!(grid_columns(440), 1);
        assert_eq!(grid_columns(1060), 3);
    }
}

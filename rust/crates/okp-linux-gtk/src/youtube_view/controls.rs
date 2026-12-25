//! Navigation and editing surfaces. A narrow window shows the rail as a drawer.
#![allow(deprecated)]
use super::model::context;
use super::*;

const SORT: [(&str, SortMode); 6] = [
    ("For Me", SortMode::ForMe),
    ("Newest", SortMode::Newest),
    ("Oldest", SortMode::Oldest),
    ("Duration ↑", SortMode::DurationAsc),
    ("Duration ↓", SortMode::DurationDesc),
    ("Viewed", SortMode::Viewed),
];
const LIVE: [(&str, LiveMode); 3] = [
    ("Separate", LiveMode::Separate),
    ("Hide", LiveMode::Hide),
    ("Mix", LiveMode::Inline),
];
const LENGTH: [(&str, DurationFilter); 4] = [
    ("All lengths", DurationFilter::Any),
    ("Quick <10m", DurationFilter::QuickUnder10m),
    ("Standard", DurationFilter::Standard10To30m),
    ("Deep Dive 30m+", DurationFilter::DeepDiveOver30m),
];
const STATUS: [(&str, StatusFilter); 4] = [
    ("Unwatched", StatusFilter::Unwatched),
    ("In Progress", StatusFilter::InProgress),
    ("Viewed", StatusFilter::Viewed),
    ("All", StatusFilter::All),
];

fn heading(text: &str) -> gtk::Label {
    label(text, "yt-heading")
}
fn name<T: PartialEq>(items: &[(&'static str, T)], selected: T) -> &'static str {
    items
        .iter()
        .find(|(_, v)| *v == selected)
        .map_or("", |(s, _)| s)
}

/// Channels built at once: more than a tall window shows.
const FIRST_CHANNELS: usize = 40;
/// Channels added in one turn of the main loop after that.
const CHANNEL_STEP: usize = 20;

struct ChannelLook {
    id: String,
    name: String,
    count: usize,
    current: bool,
}
/// The channel list of the rail. `buttons` is the part of `looks` that has widgets.
#[derive(Default)]
pub(super) struct ChannelRows {
    looks: Vec<ChannelLook>,
    buttons: Vec<gtk::Button>,
    serial: u64,
}

impl YoutubeView {
    fn choices<T: Copy + PartialEq + 'static>(
        self: &Rc<Self>,
        box_: &gtk::Box,
        items: &[(&str, T)],
        current: T,
        set: fn(&mut ViewPrefs, T),
    ) {
        for &(title, value) in items {
            let b = self.action(title, "", move |v| {
                v.reset();
                v.prefs(|p| set(p, value));
            });
            selected(&b, current == value);
            b.add_css_class("yt-choice");
            box_.append(&b);
        }
    }
    pub(super) fn toolbar(self: &Rc<Self>) {
        let m = self.data.borrow();
        let p = &m.prefs;
        let width = self.pane_width();
        let tight = width < 600;
        // Keep the editable and its internal focus widget mounted across fetches.
        while let Some(child) = self
            .search
            .prev_sibling()
            .or_else(|| self.search.next_sibling())
        {
            self.header.remove(&child);
        }
        clear(&self.filters);
        clear(&self.banner);
        let rail = self.action("☰", "Channels and groups  [", |v| {
            v.dispatch(Action::Rail)
        });
        rail.set_icon_name("okp-view-list-symbolic");

        if width >= 600 && !matches!(m.feed, FeedKind::Search(_)) {
            let l = label(&m.title(), "yt-title");
            l.set_max_width_chars(22);
            l.set_ellipsize(pango::EllipsizeMode::End);
            self.header.prepend(&l);
        }
        self.search.set_placeholder_text(Some(if tight {
            "Filter or search"
        } else {
            "Filter feed  ·  Enter to search YouTube"
        }));
        self.header.prepend(&rail);
        let global = self.action(
            if tight { "Go" } else { "Search YouTube" },
            "Search all of YouTube  Enter",
            Self::search_global,
        );
        global.add_css_class("yt-global");
        self.header.append(&global);
        for (title, mode) in [("List", ViewMode::List), ("Grid", ViewMode::Grid)] {
            let b = self.action(title, "", move |v| v.prefs(|p| p.view_mode = mode));
            b.add_css_class("yt-tab");
            selected(&b, p.view_mode == mode);
            self.header.append(&b);
        }
        let refresh = self.action(
            if self.busy.get() { "…" } else { "↻" },
            "Refresh",
            |v| {
                let key = v.data.borrow().key().unwrap_or(FeedKey::Subscriptions);
                if key == FeedKey::Subscriptions && !v.data.borrow().signed {
                    v.identify(true);
                    return;
                }
                v.fetch(Some(key), None);
            },
        );
        refresh.set_sensitive(!self.busy.get());
        refresh.add_css_class("yt-refresh");
        self.header.append(&refresh);
        let (more, body) = menu("⋯", "YouTube options");
        body.append(&self.action("Undo  (Z)", "", |v| v.dispatch(Action::Undo)));
        body.append(&self.action("Export backup JSON…", "", |v| v.backup(false)));
        body.append(
            &self.action("Import backup JSON…", "Merge newer records", |v| {
                v.backup(true)
            }),
        );
        more.set_sensitive(m.writable());
        self.header.append(&more);
        if tight {
            let l = label(&m.title(), "yt-title");
            clip(&l);
            self.filters.append(&l);
            let (status, body) = menu(name(&STATUS, p.status_filter), "Watch status");
            self.choices(&body, &STATUS, p.status_filter, |p, x| p.status_filter = x);
            self.filters.append(&status);
        } else {
            self.choices(&self.filters, &STATUS, p.status_filter, |p, x| {
                p.status_filter = x
            });
        }
        let (filters, body) = menu(
            if width >= 850 {
                "Live & length"
            } else {
                "Filters"
            },
            "Shorts, live videos, premieres and duration",
        );
        let shorts = self.action("Hide Shorts", "", |v| {
            v.reset();
            v.prefs(|p| p.hide_shorts = !p.hide_shorts)
        });
        selected(&shorts, p.hide_shorts);
        shorts.add_css_class("yt-choice");
        if width >= 850 {
            self.filters.append(&shorts);
        } else {
            body.append(&shorts);
        }
        body.append(&heading("Live & Premieres"));
        self.choices(&body, &LIVE, p.live_mode, |p, x| p.live_mode = x);
        body.append(&heading("Duration"));
        self.choices(&body, &LENGTH, p.duration_filter, |p, x| {
            p.duration_filter = x
        });
        selected(
            &filters,
            p.live_mode != LiveMode::Separate || p.duration_filter != DurationFilter::Any,
        );
        self.filters.append(&filters);
        if !tight {
            let spacer = row(0);
            spacer.set_hexpand(true);
            self.filters.append(&spacer);
        }
        let (sort, body) = menu(name(&SORT, p.sort_mode), "Sort by");
        body.append(&heading("Sort by"));
        self.choices(&body, &SORT, p.sort_mode, |p, x| p.sort_mode = x);
        self.filters.append(&sort);
        if m.damaged
            || m.private
            || (!m.signed && matches!(m.feed, FeedKind::ForMe | FeedKind::AllSubscriptions))
        {
            let note = if m.damaged {
                "Your local YouTube data could not be read. Changes are paused."
            } else if m.private {
                "Private session · Read only. Account feeds are off. Search YouTube without signing in."
            } else if m.cache.feed(&FeedKey::Subscriptions).is_some() {
                "Signed out · Showing cached videos. Connect YouTube to refresh subscriptions."
            } else {
                "Connect YouTube to see subscriptions. Search and local lists work signed out."
            };
            let box_ = if width < 850 { column(4) } else { row(10) };
            box_.add_css_class("yt-banner");
            let l = label(note, "yt-note");
            l.set_hexpand(true);
            l.set_wrap(true);
            box_.append(&l);
            if !m.private && !m.damaged {
                let b = self.action("Open YouTube sign-in settings", "", |v| {
                    if let Some(p) = v.player.upgrade() {
                        open_settings_window_at_page(
                            &v.window,
                            p,
                            v.toast.clone(),
                            Some(SettingsPage::Integration),
                        );
                    }
                });
                b.add_css_class("yt-global");
                box_.append(&b);
            }
            self.banner.append(&box_);
        } else if matches!(
            m.feed,
            FeedKind::ForMe | FeedKind::AllSubscriptions | FeedKind::Group(_)
        ) && let Some(note) = m.cache.account_note()
        {
            let bar = row(6);
            bar.add_css_class("yt-banner");
            let l = label(note, "yt-note");
            l.set_wrap(true);
            bar.append(&l);
            self.banner.append(&bar);
        }
        if let FeedKind::Search(q) = &m.feed {
            let bar = row(6);
            bar.add_css_class("yt-banner");
            let l = label(&format!("YouTube results for “{q}”"), "yt-note");
            clip(&l);
            bar.append(&l);
            let id = m
                .manager
                .state()
                .active_saved_topics()
                .find(|t| t.query == normalize_keyword(q))
                .map(|t| t.id.clone());
            let query = q.clone();
            let b = self.action(
                if id.is_some() {
                    "Remove topic"
                } else {
                    "+ Save topic"
                },
                "",
                move |v| {
                    v.edit(|s| {
                        if let Some(id) = &id {
                            s.remove_saved_topic(id, now());
                        } else {
                            s.add_saved_topic(&query, None, now());
                        }
                    });
                },
            );
            b.set_sensitive(m.writable());
            bar.append(&b);
            self.banner.append(&bar);
        }
    }
    fn nav(self: &Rc<Self>, title: &str, feed: FeedKind, count: usize) -> gtk::Button {
        let current = self.data.borrow().feed == feed;
        let b = self.action("", title, move |v| v.navigate(feed.clone()));
        let line = row(6);
        let l = label(title, "yt-name");
        clip(&l);
        line.append(&l);
        line.append(&label(&count.to_string(), "yt-count"));
        b.set_child(Some(&line));
        b.set_hexpand(true);
        b.add_css_class("yt-nav");
        selected(&b, current);
        b
    }
    pub(super) fn render_rail(self: &Rc<Self>) {
        if !self.rail.is_visible() {
            return;
        }
        clear(&self.navigation);
        let m = self.data.borrow();
        let s = m.manager.state();
        let add = |title: &str, feed: FeedKind| {
            let mut query = FeedQuery::new(feed.clone(), &m.prefs);
            query.status = StatusFilter::Unwatched;
            let result = run_query(&query, &m.cache, s, context(), RankerHooks::default());
            self.nav(title, feed, result.items.len() + result.live.len())
        };
        if self.width.get() < 760 {
            self.navigation
                .append(&self.action("‹  Back to videos", "", |v| v.dispatch(Action::Rail)));
        }
        self.navigation.append(&heading("Feeds"));
        for (title, feed) in [
            ("✦  For Me", FeedKind::ForMe),
            ("Subscriptions", FeedKind::AllSubscriptions),
            ("Watch Later", FeedKind::WatchLater),
            ("Favorites  ★", FeedKind::Favorites),
        ] {
            self.navigation.append(&add(title, feed));
        }
        self.navigation.append(&heading("Groups & Topics"));
        for group in s.active_groups() {
            let line = row(2);
            let suffix = if group.preferred_time == context().day_part() {
                " ↑"
            } else {
                ""
            };
            line.append(&add(
                &format!("{}{}", group.name, suffix),
                FeedKind::Group(group.id.clone()),
            ));
            let g = group.clone();
            let edit = self.action("⋯", "Edit group", move |v| {
                v.group_dialog(Some(g.clone()))
            });
            edit.set_sensitive(m.writable());
            line.append(&edit);
            self.navigation.append(&line);
        }
        for t in s.active_saved_topics() {
            self.navigation.append(&add(
                &format!("⌕  {}", t.query),
                FeedKind::Search(t.query.clone()),
            ));
        }
        let new = self.action("+  New group", "", |v| v.group_dialog(None));
        new.set_sensitive(m.writable());
        new.add_css_class("yt-global");
        self.navigation.append(&new);
        self.navigation.append(&heading("Pinned  ★"));
        let counts = channel_counts(&m.cache, s);
        let mut any = false;
        for c in s.channels.values().filter(|c| c.pinned_favorite) {
            any = true;
            self.navigation.append(&self.nav(
                &c.name,
                FeedKind::Channel(c.channel_id.clone()),
                *counts.get(&c.channel_id).unwrap_or(&0),
            ));
        }
        if !any {
            self.navigation
                .append(&label("Pin channels from ⋯", "yt-hint"));
        }
        self.navigation.append(&heading(&format!(
            "All Channels  ·  {}",
            m.cache.channels.len()
        )));
        self.channels();
    }
    /// The channel list. An account follows hundreds of channels: rows that stay are updated
    /// in place, and a new list is filled in after the first screen of it.
    pub(super) fn channels(self: &Rc<Self>) {
        let looks: Vec<ChannelLook> = {
            let m = self.data.borrow();
            let counts = channel_counts(&m.cache, m.manager.state());
            let q = self.channel_filter.text().to_lowercase();
            m.cache
                .channels
                .iter()
                .filter(|c| {
                    c.name.to_lowercase().contains(&q)
                        || c.handle
                            .as_ref()
                            .is_some_and(|h| h.to_lowercase().contains(&q))
                })
                .map(|c| ChannelLook {
                    id: c.channel_id.clone(),
                    name: c.name.clone(),
                    count: *counts.get(&c.channel_id).unwrap_or(&0),
                    current: matches!(&m.feed, FeedKind::Channel(id) if *id == c.channel_id),
                })
                .collect()
        };
        let mut rows = self.channel_rows.borrow_mut();
        if rows.looks.len() == looks.len()
            && rows
                .looks
                .iter()
                .zip(&looks)
                .all(|(old, new)| old.id == new.id && old.name == new.name)
        {
            for ((button, old), new) in rows.buttons.iter().zip(&rows.looks).zip(&looks) {
                if old.count != new.count
                    && let Some(count) = button
                        .child()
                        .and_then(|line| line.last_child())
                        .and_downcast::<gtk::Label>()
                {
                    count.set_text(&new.count.to_string());
                }
                if old.current != new.current {
                    selected(button, new.current);
                }
            }
            rows.looks = looks;
            return;
        }
        clear(&self.channel_list);
        rows.buttons.clear();
        rows.looks = looks;
        rows.serial += 1;
        let serial = rows.serial;
        drop(rows);
        let first = if self.started.get() {
            FIRST_CHANNELS
        } else {
            CHANNEL_STEP
        };
        if self.add_channels(first) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(FILL_DELAY, move || {
            glib::idle_add_local(move || match weak.upgrade() {
                Some(v)
                    if v.channel_rows.borrow().serial == serial
                        && !v.add_channels(CHANNEL_STEP) =>
                {
                    glib::ControlFlow::Continue
                }
                _ => glib::ControlFlow::Break,
            });
        });
    }
    pub(super) fn complete_first_channels(self: &Rc<Self>) {
        let built = self.channel_rows.borrow().buttons.len();
        self.add_channels(FIRST_CHANNELS.saturating_sub(built));
    }
    /// The next `count` channels; whether the list is complete.
    fn add_channels(self: &Rc<Self>, count: usize) -> bool {
        let mut rows = self.channel_rows.borrow_mut();
        let start = rows.buttons.len();
        let end = (start + count).min(rows.looks.len());
        for index in start..end {
            let look = &rows.looks[index];
            let button = self.nav(&look.name, FeedKind::Channel(look.id.clone()), look.count);
            self.channel_list.append(&button);
            if !self.page.is_mapped() {
                button.measure(gtk::Orientation::Horizontal, -1);
            }
            rows.buttons.push(button);
        }
        end == rows.looks.len()
    }
    fn dialog(&self, title: &str) -> gtk::Dialog {
        let dialog = gtk::Dialog::builder()
            .title(title)
            .modal(true)
            .transient_for(&self.window)
            .default_width(340)
            .build();
        window_frame::command(&dialog);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Save", gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        let body = dialog.content_area();
        body.set_spacing(8);
        body.set_margin_top(16);
        body.set_margin_bottom(16);
        body.set_margin_start(16);
        body.set_margin_end(16);
        dialog
    }
    fn group_dialog(self: &Rc<Self>, group: Option<TopicGroup>) {
        let dialog = self.dialog(if group.is_some() {
            "Edit group"
        } else {
            "New group"
        });
        let body = dialog.content_area();
        let name = gtk::Entry::builder()
            .placeholder_text("Group name")
            .activates_default(true)
            .max_length(80)
            .build();
        body.append(&name);
        let weight = gtk::SpinButton::with_range(0.5, 2., 0.05);
        weight.set_digits(2);
        weight.set_value(1.);
        body.append(&label("Weight (×)", "yt-note"));
        body.append(&weight);
        let times = [
            DayPart::Any,
            DayPart::Morning,
            DayPart::Afternoon,
            DayPart::Evening,
        ];
        let time = gtk::DropDown::from_strings(&["Any", "Morning", "Afternoon", "Evening"]);
        body.append(&label("Preferred time", "yt-note"));
        body.append(&time);
        if let Some(g) = &group {
            name.set_text(&g.name);
            weight.set_value(2f64.powf(f64::from(g.weight) / 10.));
            time.set_selected(
                times
                    .iter()
                    .position(|t| *t == g.preferred_time)
                    .unwrap_or(0) as u32,
            );
            dialog.add_button("Delete", gtk::ResponseType::Reject);
        }
        let v = self.clone();
        dialog.connect_response(move |d, response| {
            let text = name.text();
            let text = text.trim();
            if response == gtk::ResponseType::Accept {
                if text.is_empty() {
                    name.grab_focus();
                    return;
                }
                // The core stores additive ranking steps. Each doubling spans ten steps.
                let w = (weight.value().log2() * 10.).round() as i8;
                let Some(&part) = times.get(time.selected() as usize) else {
                    time.grab_focus();
                    return;
                };
                v.edit(|s| {
                    if let Some(mut g) = group.clone() {
                        g.name = text.into();
                        g.weight = w;
                        g.preferred_time = part;
                        s.update_group(g, now());
                    } else {
                        s.add_group(text, GroupColor::Accent, w, part, now());
                    }
                });
            } else if response == gtk::ResponseType::Reject
                && let Some(g) = &group
            {
                if v.data.borrow().feed == FeedKind::Group(g.id.clone()) {
                    v.data.borrow_mut().feed = FeedKind::ForMe;
                }
                v.edit(|s| {
                    s.remove_group(&g.id, now());
                });
            }
            d.close();
        });
        dialog.present();
    }
    pub(super) fn assign(self: &Rc<Self>, id: String, name: String) {
        let dialog = self.dialog("Assign channel to groups");
        let list = column(6);
        let scroller = scroll(&list);
        scroller.set_min_content_height(180);
        dialog.content_area().append(&scroller);
        let m = self.data.borrow();
        let s = m.manager.state();
        let mut checks = Vec::new();
        for group in s.active_groups() {
            let b = gtk::CheckButton::with_label(&group.name);
            b.set_active(
                s.channel(&id)
                    .is_some_and(|c| c.group_ids.contains(&group.id)),
            );
            list.append(&b);
            checks.push((group.id.clone(), b));
        }
        let v = self.clone();
        dialog.connect_response(move |d, r| {
            if r == gtk::ResponseType::Accept {
                v.edit(|s| {
                    s.edit_channel(&id, &name, now(), |p| {
                        p.group_ids = checks
                            .iter()
                            .filter(|(_, b)| b.is_active())
                            .map(|(id, _)| id.clone())
                            .collect();
                    });
                });
            }
            d.close();
        });
        dialog.present();
    }
    pub(super) fn keyword(self: &Rc<Self>) {
        let dialog = self.dialog("Hide keyword");
        let entry = gtk::Entry::builder()
            .placeholder_text("Word or phrase")
            .activates_default(true)
            .max_length(150)
            .build();
        dialog.content_area().append(&entry);
        let v = self.clone();
        dialog.connect_response(move |d, r| {
            if r == gtk::ResponseType::Accept {
                v.apply(TriageAction::HideKeyword {
                    keyword: entry.text().into(),
                    hidden: true,
                });
            }
            d.close();
        });
        dialog.present();
    }
    fn backup(self: &Rc<Self>, import: bool) {
        let v = self.clone();
        let dialog = gtk::FileDialog::builder()
            .title(if import {
                "Import and merge backup"
            } else {
                "Export backup"
            })
            .build();
        let done = move |result: Result<gtk::gio::File, glib::Error>| {
            let Some(path) = result.ok().and_then(|f| f.path()) else {
                return;
            };
            if !v.data.borrow().writable() {
                return;
            }
            if import {
                let mut merged = v.data.borrow().manager.state().clone();
                let result = model::read_limited(&path, 16 * 1024 * 1024)
                    .ok_or(ImportError::InvalidJson)
                    .and_then(|text| import_state_json(&mut merged, &text, ImportMode::Merge));
                if let Err(error) = result {
                    v.toast.show(match error {
                        ImportError::TooLarge => {
                            "Merged YouTube backup exceeds 50,000 entries per list or 16 MiB"
                        }
                        _ => "Could not read this YouTube backup",
                    });
                    return;
                }
                let mut m = v.data.borrow_mut();
                m.prefs = merged.view_prefs.clone();
                m.manager = YoutubeManager::new(YoutubeUserState::default(), false);
                drop(m);
                v.edit(|state| *state = merged);
            } else {
                let configured = v
                    .player
                    .upgrade()
                    .and_then(|p| p.borrow().settings.youtube_cookies_file());
                if protected_export(&path, configured) {
                    v.toast
                        .show("Choose a backup file separate from YouTube sign-in");
                    return;
                }
                let json = export_state_json(v.data.borrow().manager.state());
                let result = gtk::gio::File::for_path(path).replace_contents(
                    json.as_bytes(),
                    None,
                    false,
                    gtk::gio::FileCreateFlags::PRIVATE
                        | gtk::gio::FileCreateFlags::REPLACE_DESTINATION,
                    gtk::gio::Cancellable::NONE,
                );
                v.toast.show(if result.is_ok() {
                    "Backup exported"
                } else {
                    "Backup could not be saved"
                });
            }
        };
        if import {
            dialog.open(Some(&self.window), gtk::gio::Cancellable::NONE, done);
        } else {
            dialog.set_initial_name(Some("youtube-backup.json"));
            dialog.save(Some(&self.window), gtk::gio::Cancellable::NONE, done);
        }
    }
}

fn channel_counts(cache: &FeedCache, state: &YoutubeUserState) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    let mut seen = HashSet::new();
    for (_, v) in cache.entries() {
        if let Some(id) = &v.channel_id
            && seen.insert(&v.video_id)
            && watch_status(v, state) != WatchStatus::Viewed
        {
            *counts.entry(id.clone()).or_default() += 1;
        }
    }
    counts
}

fn protected_export(path: &std::path::Path, configured: Option<PathBuf>) -> bool {
    path.file_name()
        .is_some_and(|n| n == "cookies.txt" || n == "youtube-cookies.txt")
        || crate::youtube_signin::is_managed_cookies_file(path)
        || configured.is_some_and(|cookies| {
            cookies == path
                || (path.exists()
                    && cookies
                        .canonicalize()
                        .is_ok_and(|p| Some(p) == path.canonicalize().ok()))
        })
}

#[test]
fn youtube_export_protects_cookie_files() {
    assert!(protected_export(
        &crate::youtube_signin::managed_cookies_file_path(),
        None
    ));
    assert!(protected_export("other/youtube-cookies.txt".as_ref(), None));
    assert!(protected_export(
        "account.jar".as_ref(),
        Some("account.jar".into())
    ));
    assert!(!protected_export("backup.json".as_ref(), None));
}

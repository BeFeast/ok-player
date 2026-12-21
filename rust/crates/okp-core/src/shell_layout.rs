//! Portable sizing rules for the player shell: the drawer over the video, the Music grid,
//! the Now Playing page, the Home shelf and window-button ownership.
//!
//! The shells only measure the window and apply these numbers, so every platform shares
//! the same proportions and the rules can be tested without a display.

use std::ops::Range;

/// Narrowest Chapters / Up Next drawer.
pub const SIDE_PANEL_MIN_WIDTH: i32 = 316;

/// Below this window width the drawer spans the window: the picture is a letterboxed strip
/// there, and a 316 pixel drawer would cut titles to keep a sliver of it visible.
pub const SIDE_PANEL_SPAN_BELOW: i32 = 560;

/// The Chapters / Up Next drawer width for a window `window_width` logical pixels wide.
/// The drawer takes 30% of a landscape window, between 340 and 520 pixels, so long
/// chapter titles get real width without covering most of the picture. A window too
/// narrow for a drawer beside the picture gives the drawer its whole width instead.
pub fn side_panel_width(window_width: i32) -> i32 {
    if window_width < SIDE_PANEL_SPAN_BELOW {
        (window_width - 28).max(240)
    } else if window_width < 708 {
        (window_width - 28).clamp(240, SIDE_PANEL_MIN_WIDTH)
    } else {
        let share = ((f64::from(window_width) * 0.30).round() as i32).clamp(340, 520);
        let cap = window_width * 45 / 100;
        share.min(cap).max(SIDE_PANEL_MIN_WIDTH)
    }
}

/// Width of the Music album grid beside the album detail.
pub fn music_grid_pane_width(window_width: i32) -> i32 {
    ((f64::from(window_width) * 0.34).round() as i32).clamp(292, 640)
}

/// Narrowest album card in the Music grid.
pub const MUSIC_CARD_MIN_WIDTH: i32 = 172;

/// Album columns that fit a grid pane `pane_width` wide with `pad` on each side.
pub fn music_grid_columns(pane_width: i32, pad: i32, gap: i32) -> i32 {
    let usable = pane_width - 2 * pad + gap;
    (usable / (MUSIC_CARD_MIN_WIDTH + gap)).clamp(2, 4)
}

/// Columns for the four start tiles in `available` pixels: all four in a row when they fit
/// at `min_tile` each, otherwise two rows of two. Three and an orphan reads as a mistake.
pub fn start_tile_columns(available: i32, min_tile: i32, spacing: u32) -> u32 {
    let four = 4 * min_tile + 3 * spacing as i32;
    if available >= four { 4 } else { 2 }
}

/// Width of each large start tile: the row's share of `available`, kept between 200 and
/// 300 pixels in a row of four and up to 380 in rows of two.
pub fn start_tile_width(available: i32, columns: u32, spacing: u32) -> i32 {
    let columns = columns.max(1) as i32;
    let share = (available - (columns - 1) * spacing as i32) / columns;
    share.clamp(200, if columns >= 4 { 300 } else { 380 })
}

/// How the Now Playing page arranges the artwork and the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NowPlayingLayout {
    /// Artwork beside the text instead of above it.
    pub side_by_side: bool,
    /// Square artwork edge.
    pub art: i32,
    /// Upcoming queue rows shown beside the artwork.
    pub upcoming_rows: usize,
}

/// The Now Playing arrangement for the content area between the top strip and the bar.
///
/// A landscape area puts the artwork on the left and the title, artist, album and the next
/// tracks on the right, the way a desktop music player uses a wide window. A portrait or
/// tiny area stacks the artwork above the text.
pub fn now_playing_layout(content_width: i32, content_height: i32) -> NowPlayingLayout {
    let landscape = content_width >= 880 && content_height >= 360;
    if landscape {
        let art = (content_height - 120)
            .min((f64::from(content_width) * 0.36).round() as i32)
            .clamp(240, 520);
        // The text column holds about 190 px of headings above the rows.
        let rows = ((art - 190) / 44).clamp(0, 7) as usize;
        return NowPlayingLayout {
            side_by_side: true,
            art,
            upcoming_rows: rows,
        };
    }
    NowPlayingLayout {
        side_by_side: false,
        art: (content_width - 92)
            .min(content_height - 176)
            .clamp(120, 420),
        upcoming_rows: 0,
    }
}

/// The history items the Home shelf shows below the hero, which already shows item 0.
pub fn home_history_shelf(total: usize, limit: usize) -> Range<usize> {
    1.min(total)..total.min(1 + limit)
}

/// Whether a GTK `gtk-decoration-layout` value asks the application to draw any of the
/// minimize, maximize or close buttons. An empty layout (`":"`) means the desktop draws
/// them, or deliberately offers none.
pub fn decoration_layout_has_window_buttons(layout: &str) -> bool {
    layout
        .split([':', ','])
        .any(|part| matches!(part.trim(), "minimize" | "maximize" | "close"))
}

/// The minimize, maximize and close buttons a shell draws in its own top strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowButtons {
    pub minimize: bool,
    pub maximize: bool,
    pub close: bool,
}

impl WindowButtons {
    /// Every button, for a desktop that leaves the whole frame to the application.
    pub const ALL: Self = Self {
        minimize: true,
        maximize: true,
        close: true,
    };

    pub fn count(self) -> i32 {
        i32::from(self.minimize) + i32::from(self.maximize) + i32::from(self.close)
    }
}

/// The window buttons a GTK `gtk-decoration-layout` value asks the application to draw.
///
/// A desktop that frames windows itself publishes a layout without them (`":"`), and the
/// player then draws none: a second set under the desktop's own titlebar is clutter. A
/// layout that lists only some buttons gets only those, as GTK's header bars do.
pub fn decoration_layout_window_buttons(layout: &str) -> WindowButtons {
    let mut buttons = WindowButtons::default();
    for part in layout.split([':', ',']) {
        match part.trim() {
            "minimize" => buttons.minimize = true,
            "maximize" => buttons.maximize = true,
            "close" => buttons.close = true,
            _ => {}
        }
    }
    buttons
}

/// The title a shell shows for the playing media: a recognised media file extension is
/// dropped, so a file reads the same in the player as it does in History and on Home.
pub fn presentation_title(title: &str) -> &str {
    let title = title.trim();
    match title.rsplit_once('.') {
        Some((stem, extension))
            if !stem.trim().is_empty()
                && crate::media_formats::extensions()
                    .any(|known| known[1..].eq_ignore_ascii_case(extension)) =>
        {
            stem.trim_end()
        }
        _ => title,
    }
}

/// Tallest list the Chapters / Up Next drawer may show in a window `window_height` tall,
/// between the top strip and the transport. The drawer is as tall as its rows up to this,
/// so a queue of one item is a short card instead of a slab over the picture.
pub fn side_panel_list_max_height(
    window_height: i32,
    top_inset: i32,
    bottom_inset: i32,
    header_height: i32,
) -> i32 {
    (window_height - top_inset - bottom_inset - header_height).max(96)
}

/// Height of the Home lead in a window `window_height` tall whose page is `content_width`
/// wide.
///
/// The artwork is the band, so the band is the tallest thing on the page: 42% of the
/// window between 240 and 400 pixels. A narrow page stacks its text over the picture and
/// keeps the band shorter, so the first rows under it stay on the first screen. The height
/// never depends on whether the item has artwork: a poster that arrives a second after
/// the page is shown appears in its place and moves nothing below it.
pub fn home_band_height(content_width: i32, window_height: i32) -> i32 {
    let window_height = f64::from(window_height.max(0));
    if content_width < HOME_NARROW_WIDTH {
        ((window_height * 0.32).round() as i32).clamp(208, 280)
    } else {
        // 380 at 800: a still keeps its people and title cards, as Mac's 384 band does.
        ((window_height * 0.475).round() as i32).clamp(256, 420)
    }
}

/// Where a still is read from when the band crops it: a quarter of the way down, so faces
/// and title cards in the upper part of a frame survive a wide crop.
pub const HOME_STILL_FOCAL_Y: f64 = 0.25;

/// Height to give a picture that covers a `band_width` x `band_height` band and is aligned
/// to the band's top edge, so that a still of `image_aspect` (width / height) cropped to the
/// band keeps the point `focal_y` (0 = top, 1 = bottom) where a centred crop would put the
/// band's centre line. A picture centres what it covers inside its own height; making that
/// height taller than the band and clipping the rest moves the visible window up.
///
/// A still narrower than the band's own shape is cropped left and right only, and needs no
/// more than the band.
pub fn focal_cover_height(
    band_width: i32,
    band_height: i32,
    image_aspect: f64,
    focal_y: f64,
) -> i32 {
    if band_width <= 0 || band_height <= 0 || !image_aspect.is_finite() || image_aspect <= 0.0 {
        return band_height.max(0);
    }
    let scaled = f64::from(band_width) / image_aspect;
    let band = f64::from(band_height);
    if scaled <= band {
        return band_height;
    }
    let focal = focal_y.clamp(0.0, 0.5);
    // The image's top sits at -(scaled - band) * focal; centred in `height`, it sits at
    // (height - scaled) / 2. Equal when height = scaled - 2 * focal * (scaled - band).
    let height = scaled - 2.0 * focal * (scaled - band);
    (height.round() as i32).max(band_height)
}

/// Below this page width Home is one column: the lead's scrim runs bottom-up and the
/// items to continue are rows instead of cards.
pub const HOME_NARROW_WIDTH: i32 = 640;

/// Side of the square cover a music lead shows beside its text.
pub fn home_cover_size(content_width: i32, band_height: i32) -> i32 {
    let by_height = band_height - 56;
    let by_width = if content_width < HOME_NARROW_WIDTH {
        content_width * 26 / 100
    } else {
        content_width * 22 / 100
    };
    by_height.min(by_width).clamp(72, 240)
}

/// Which recent item leads Home: the one playing in this window, else the most recent one
/// that can be resumed, else the most recent. `resumable` is in recency order.
pub fn home_lead_index(active: Option<usize>, resumable: &[bool]) -> usize {
    active
        .filter(|index| *index < resumable.len())
        .or_else(|| resumable.iter().position(|resumable| *resumable))
        .unwrap_or(0)
}

/// The items listed under the lead, in recency order and without the lead itself: first
/// the ones that can be resumed (at most `continue_limit`, shown with their pictures),
/// then everything else (at most `recent_limit`, shown as compact rows). An item beyond
/// the first limit is not dropped: it joins the rows.
pub fn home_shelves(
    resumable: &[bool],
    lead: Option<usize>,
    continue_limit: usize,
    recent_limit: usize,
) -> (Vec<usize>, Vec<usize>) {
    let mut to_continue = Vec::new();
    let mut recent = Vec::new();
    for (index, resumable) in resumable.iter().enumerate() {
        if Some(index) == lead {
            continue;
        }
        if *resumable && to_continue.len() < continue_limit {
            to_continue.push(index);
        } else if recent.len() < recent_limit {
            recent.push(index);
        }
    }
    (to_continue, recent)
}

/// Height of the browse top bar: one quiet row above the content.
pub const TOP_BAR_HEIGHT: i32 = 48;

/// Whether the destinations fold into the current tab's name with a chevron. Four text tabs
/// stay visible from 640 pixels up.
pub fn top_bar_tabs_fold(window_width: i32) -> bool {
    window_width < 640
}

/// Width of the command field in a window `window_width` wide, or 0 where only its icon
/// fits. The now-playing chip takes the centre while something is parked, so the field
/// gives way to it sooner.
pub fn top_bar_command_width(window_width: i32, chip_shown: bool) -> i32 {
    let (full, short) = if chip_shown { (1100, 900) } else { (900, 720) };
    if window_width >= full {
        240
    } else if window_width >= short {
        180
    } else {
        0
    }
}

/// What the bar's state chips keep in a window too narrow for all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopBarRoom {
    /// The now-playing chip names its title; without it the chip is its cover and Play/Pause.
    pub chip_title: bool,
    /// Longest title the chip shows before it ellipsizes, in characters.
    pub chip_title_chars: i32,
    /// The chip shows the time left.
    pub chip_time: bool,
    /// The private-session chip spells "Private"; without it the chip is its glyph.
    pub private_label: bool,
}

/// Who gives way in the bar, and in which order, as the window narrows.
///
/// The tab menu, the command field's icon and the menu never move. Of the two state
/// chips, the time left goes first (the page shows it), then the word "Private" (its
/// glyph and tooltip say the same), then the chip's title. Play/Pause and the cover stay.
pub fn top_bar_room(window_width: i32, chip_shown: bool, private_session: bool) -> TopBarRoom {
    let crowded = chip_shown && private_session;
    TopBarRoom {
        chip_title: window_width >= if crowded { 420 } else { 340 },
        // What the centre of a 440 pixel bar holds beside the fixed parts: 22 characters
        // next to the tab menu alone, 16 when the private chip is there too. A longer
        // title ellipsizes inside that.
        chip_title_chars: if window_width >= 1000 {
            24
        } else if crowded {
            16
        } else {
            22
        },
        chip_time: window_width >= if crowded { 860 } else { 760 },
        private_label: window_width >= if chip_shown { 760 } else { 380 },
    }
}

/// Whether a connected Library lists its collections as a picker instead of tabs: more
/// than four of them, or a window too narrow for any row of tabs. "This computer" is
/// always one of the entries and is not counted.
pub fn library_collections_fold(window_width: i32, collections: usize) -> bool {
    window_width < 640 || collections > 4
}

/// A shouted label in sentence case: `FROM THIS FOLDER · 3` -> `From this folder · 3`,
/// `NOW` -> `Now`. Only a label written entirely in capitals is changed, so names that
/// carry their own capitals (`YouTube`, `Up Next`) are left alone.
pub fn sentence_case(label: &str) -> String {
    if label.chars().any(char::is_lowercase) || !label.chars().any(char::is_uppercase) {
        return label.to_owned();
    }
    let mut out = String::with_capacity(label.len());
    let mut first = true;
    for character in label.chars() {
        if character.is_alphabetic() {
            if first {
                out.push(character);
                first = false;
            } else {
                out.extend(character.to_lowercase());
            }
        } else {
            out.push(character);
        }
    }
    out
}

/// Columns of History rows in a page `content_width` wide. One long row across a wide
/// window puts the title and its state a screen apart; two columns keep them together.
pub fn history_row_columns(content_width: i32) -> i32 {
    if content_width >= 1180 { 2 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_that_frames_windows_leaves_the_player_no_window_buttons() {
        let desktop = decoration_layout_window_buttons(":");
        assert_eq!(desktop, WindowButtons::default());
        assert_eq!(desktop.count(), 0);
        let full = decoration_layout_window_buttons("icon:minimize,maximize,close");
        assert_eq!(full, WindowButtons::ALL);
        assert_eq!(full.count(), 3);
        let close_only = decoration_layout_window_buttons("appmenu:close");
        assert_eq!(
            close_only,
            WindowButtons {
                minimize: false,
                maximize: false,
                close: true
            }
        );
        assert_eq!(close_only.count(), 1);
        assert_eq!(
            decoration_layout_window_buttons("menu:appmenu"),
            WindowButtons::default()
        );
    }

    #[test]
    fn the_playing_title_drops_a_media_extension_and_nothing_else() {
        assert_eq!(presentation_title("Field Study.mkv"), "Field Study");
        assert_eq!(presentation_title("  01 Intro.FLAC "), "01 Intro");
        assert_eq!(presentation_title("Vol. 2"), "Vol. 2");
        assert_eq!(presentation_title("Dr. Strangelove"), "Dr. Strangelove");
        assert_eq!(presentation_title("notes.txt"), "notes.txt");
        assert_eq!(presentation_title(".mkv"), ".mkv");
        assert_eq!(presentation_title("Part 1.5"), "Part 1.5");
        assert_eq!(presentation_title(""), "");
    }

    #[test]
    fn a_short_queue_makes_a_short_drawer() {
        assert_eq!(side_panel_list_max_height(540, 54, 114, 58), 314);
        assert_eq!(side_panel_list_max_height(1080, 54, 114, 58), 854);
        assert_eq!(side_panel_list_max_height(200, 54, 114, 58), 96);
    }

    #[test]
    fn the_home_lead_is_the_tallest_thing_on_the_page_and_fits_a_narrow_one() {
        assert_eq!(home_band_height(1280, 800), 380);
        assert_eq!(home_band_height(1716, 1080), 420);
        assert_eq!(home_band_height(960, 540), 257);
        // One column: the band leaves the first rows on the first screen.
        assert_eq!(home_band_height(440, 800), 256);
        assert_eq!(home_band_height(440, 400), 208);
        for height in (300..2200).step_by(20) {
            assert!(home_band_height(440, height) <= home_band_height(1280, height));
            assert!(home_band_height(1280, height) * 2 <= height.max(480) + 400);
        }
        // The square cover of a music lead always fits inside the band and beside the text.
        for width in (360..2600).step_by(20) {
            let band = home_band_height(width, 800);
            let cover = home_cover_size(width, band);
            assert!(cover + 56 <= band.max(128), "{cover} in {band} at {width}");
            assert!(cover * 100 <= width * 30, "{cover} at {width}");
        }
        assert_eq!(home_cover_size(1280, 380), 240);
        assert_eq!(home_cover_size(440, 256), 114);
    }

    #[test]
    fn home_leads_with_what_is_playing_then_with_what_can_be_resumed() {
        assert_eq!(home_lead_index(None, &[false, true, true]), 1);
        assert_eq!(home_lead_index(Some(2), &[false, true, true]), 2);
        assert_eq!(home_lead_index(None, &[false, false]), 0);
        assert_eq!(home_lead_index(None, &[]), 0);
        // A stale index never points past the list.
        assert_eq!(home_lead_index(Some(9), &[true]), 0);
    }

    #[test]
    fn home_lists_every_item_once_with_what_can_be_resumed_first() {
        let resumable = [true, false, true, true, false, true];
        assert_eq!(
            home_shelves(&resumable, Some(0), 5, 6),
            (vec![2, 3, 5], vec![1, 4])
        );
        // Nothing leads from history (loaded media does): the first item is listed too.
        assert_eq!(
            home_shelves(&resumable, None, 5, 6),
            (vec![0, 2, 3, 5], vec![1, 4])
        );
        // Past the picture limit an item is a row, not a missing item.
        assert_eq!(
            home_shelves(&resumable, Some(0), 2, 6),
            (vec![2, 3], vec![1, 4, 5])
        );
        assert_eq!(
            home_shelves(&resumable, Some(0), 2, 1),
            (vec![2, 3], vec![1])
        );
        assert_eq!(home_shelves(&[true], Some(0), 5, 6), (vec![], vec![]));
        assert_eq!(home_shelves(&[], None, 5, 6), (vec![], vec![]));
    }

    #[test]
    fn the_bar_chips_give_way_in_order_and_never_come_back_narrower() {
        let wide = top_bar_room(1280, true, true);
        assert!(wide.chip_title && wide.chip_time && wide.private_label);
        assert_eq!(wide.chip_title_chars, 24);
        // 440 with both chips: the time and the word go, the title stays readable.
        let both = top_bar_room(440, true, true);
        assert!(both.chip_title && !both.chip_time && !both.private_label);
        assert_eq!(both.chip_title_chars, 16);
        // 440 with one chip: each keeps its words.
        assert!(top_bar_room(440, false, true).private_label);
        let chip_only = top_bar_room(440, true, false);
        assert!(chip_only.chip_title && !chip_only.chip_time);
        assert_eq!(chip_only.chip_title_chars, 22);
        // Narrower than anything shown (including 400px with longer tab names like "YouTube"
        // and three window controls): the chip is its cover and Play/Pause.
        assert!(!top_bar_room(360, true, true).chip_title);
        assert!(!top_bar_room(400, true, true).chip_title);
        for chip in [false, true] {
            for private in [false, true] {
                for width in (300..2000).step_by(10) {
                    let narrow = top_bar_room(width, chip, private);
                    let wider = top_bar_room(width + 10, chip, private);
                    assert!(narrow.chip_title <= wider.chip_title, "title at {width}");
                    assert!(narrow.chip_time <= wider.chip_time, "time at {width}");
                    assert!(
                        narrow.private_label <= wider.private_label,
                        "label at {width}"
                    );
                    assert!(narrow.chip_title_chars <= wider.chip_title_chars);
                    // The time never outlives the word, the word never outlives the title.
                    assert!(narrow.chip_time <= narrow.private_label || !private || !chip);
                    assert!(narrow.private_label <= narrow.chip_title || !chip);
                }
            }
        }
    }

    #[test]
    fn the_top_bar_folds_its_tabs_and_its_field_before_anything_overlaps() {
        assert!(top_bar_tabs_fold(440));
        assert!(top_bar_tabs_fold(639));
        assert!(!top_bar_tabs_fold(640));
        assert_eq!(top_bar_command_width(1280, false), 240);
        assert_eq!(top_bar_command_width(1280, true), 240);
        assert_eq!(top_bar_command_width(960, false), 240);
        // A parked film needs the centre: the field shortens, then becomes its icon.
        assert_eq!(top_bar_command_width(960, true), 180);
        assert_eq!(top_bar_command_width(800, true), 0);
        assert_eq!(top_bar_command_width(800, false), 180);
        assert_eq!(top_bar_command_width(440, false), 0);
        for width in (320..2600).step_by(20) {
            for chip in [false, true] {
                assert!(
                    top_bar_command_width(width, chip) <= top_bar_command_width(width + 20, chip)
                );
                assert!(top_bar_command_width(width, true) <= top_bar_command_width(width, false));
            }
        }
    }

    #[test]
    fn history_rows_pair_up_only_on_a_wide_page() {
        assert_eq!(history_row_columns(960), 1);
        assert_eq!(history_row_columns(1179), 1);
        assert_eq!(history_row_columns(1180), 2);
        assert_eq!(history_row_columns(1716), 2);
    }

    #[test]
    fn the_drawer_grows_with_the_window_and_leaves_the_video_most_of_it() {
        let compact = side_panel_width(960);
        assert!(compact >= 340, "compact drawer {compact}");
        let wide = side_panel_width(1920);
        assert!(wide >= 500, "wide drawer {wide}");
        let mut previous = 0;
        for width in (708..=3840).step_by(4) {
            let panel = side_panel_width(width);
            assert!(panel >= previous, "shrinks at {width}");
            assert!((width - panel) * 100 >= width * 55, "{panel} of {width}");
            previous = panel;
        }
    }

    #[test]
    fn a_narrow_window_keeps_a_drawer_that_fits() {
        assert_eq!(side_panel_width(600), 316);
        assert!(side_panel_width(300) <= 300 - 28);
        assert!(side_panel_width(300) >= 240);
        // A 440 pixel window has no room beside the drawer worth keeping: the drawer takes
        // the row, so a queue title is not cut to show a 110 pixel sliver of the picture.
        assert_eq!(side_panel_width(440), 412);
        assert_eq!(side_panel_width(559), 531);
        for width in 268..SIDE_PANEL_SPAN_BELOW {
            assert_eq!(side_panel_width(width), width - 28, "at {width}");
        }
    }

    #[test]
    fn a_wide_music_grid_shows_more_than_two_albums_per_row() {
        let pane = music_grid_pane_width(1920);
        assert!(music_grid_columns(pane, 16, 14) >= 3, "pane {pane}");
        assert_eq!(music_grid_columns(music_grid_pane_width(1280), 16, 14), 2);
        assert_eq!(music_grid_columns(292, 16, 14), 2);
        assert!(music_grid_columns(4000, 16, 14) <= 4);
    }

    #[test]
    fn a_landscape_now_playing_page_puts_the_artwork_beside_the_text() {
        // 1920 x 1080 with the sidebar, the top strip and the Music bar.
        let wide = now_playing_layout(1716, 951);
        assert!(wide.side_by_side);
        assert!(wide.art >= 440 && wide.art <= 520, "{wide:?}");
        assert!(wide.upcoming_rows >= 4, "{wide:?}");
        // 960 x 540 has no sidebar.
        let compact = now_playing_layout(960, 411);
        assert!(compact.side_by_side, "{compact:?}");
        assert!(compact.art >= 260 && compact.art <= 300, "{compact:?}");
    }

    #[test]
    fn a_portrait_or_tiny_now_playing_page_stacks() {
        let tall = now_playing_layout(600, 900);
        assert!(!tall.side_by_side);
        assert_eq!(tall.upcoming_rows, 0);
        assert_eq!(tall.art, 420);
        assert_eq!(now_playing_layout(200, 200).art, 120);
    }

    #[test]
    fn start_tiles_never_leave_one_alone_on_a_row() {
        for available in 0..3000 {
            let columns = start_tile_columns(available, 220, 14);
            assert!(columns == 4 || columns == 2, "{columns} at {available}");
        }
        assert_eq!(start_tile_columns(1604, 220, 14), 4);
        assert_eq!(start_tile_columns(848, 220, 14), 2);
        assert_eq!(start_tile_columns(921, 220, 14), 2);
        assert_eq!(start_tile_columns(922, 220, 14), 4);
    }

    #[test]
    fn a_wide_still_is_read_from_its_upper_third_and_a_tall_one_is_not_stretched() {
        // 1232 x 380 band, 16:9 still: scaled 693 px tall, 313 px cropped away. A centred
        // crop would drop 156 px off the top; the focal crop drops a quarter of the excess.
        let height = focal_cover_height(1232, 380, 16.0 / 9.0, HOME_STILL_FOCAL_Y);
        assert_eq!(height, 537);
        let scaled = 1232.0 * 9.0 / 16.0;
        let top = (f64::from(height) - scaled) / 2.0;
        assert!((top + (scaled - 380.0) * 0.25).abs() < 1.0, "top {top}");
        // A centred focal point needs nothing more than the band.
        assert_eq!(focal_cover_height(1232, 380, 16.0 / 9.0, 0.5), 380);
        // A still narrower than the band is cropped at its sides, never moved.
        assert_eq!(
            focal_cover_height(400, 380, 16.0 / 9.0, HOME_STILL_FOCAL_Y),
            380
        );
        // Nothing to measure yet: the band itself.
        assert_eq!(focal_cover_height(0, 380, 16.0 / 9.0, 0.25), 380);
        assert_eq!(focal_cover_height(1232, 380, f64::NAN, 0.25), 380);
        for width in (300..2600).step_by(37) {
            let height = focal_cover_height(width, 380, 16.0 / 9.0, HOME_STILL_FOCAL_Y);
            assert!(height >= 380, "{height} at {width}");
        }
    }

    #[test]
    fn collections_fold_into_a_picker_past_four_or_below_640() {
        assert!(!library_collections_fold(1280, 0));
        assert!(!library_collections_fold(1280, 4));
        assert!(library_collections_fold(1280, 5));
        assert!(library_collections_fold(1280, 12));
        assert!(library_collections_fold(639, 1));
        assert!(!library_collections_fold(640, 3));
    }

    #[test]
    fn shouted_labels_read_in_sentence_case_and_names_keep_their_capitals() {
        assert_eq!(
            sentence_case("FROM THIS FOLDER · 3"),
            "From this folder · 3"
        );
        assert_eq!(sentence_case("CHAPTERS · 6"), "Chapters · 6");
        assert_eq!(sentence_case("BOOKMARKS · 0"), "Bookmarks · 0");
        assert_eq!(sentence_case("TODAY"), "Today");
        assert_eq!(sentence_case("EARLIER THIS WEEK"), "Earlier this week");
        assert_eq!(sentence_case("NOW"), "Now");
        assert_eq!(sentence_case("NEXT"), "Next");
        assert_eq!(sentence_case("Up Next"), "Up Next");
        assert_eq!(sentence_case("YouTube"), "YouTube");
        assert_eq!(sentence_case("· 3"), "· 3");
        assert_eq!(sentence_case(""), "");
    }

    #[test]
    fn start_tiles_take_their_share_of_a_wide_page_within_bounds() {
        assert_eq!(start_tile_width(1604, 4, 14), 300);
        assert_eq!(start_tile_width(1000, 4, 14), 239);
        assert_eq!(start_tile_width(848, 2, 14), 380);
        assert_eq!(start_tile_width(420, 2, 14), 203);
        assert_eq!(start_tile_width(100, 2, 14), 200);
    }

    #[test]
    fn the_home_shelf_never_repeats_the_hero() {
        assert!(home_history_shelf(0, 6).is_empty());
        assert!(home_history_shelf(1, 6).is_empty());
        assert_eq!(home_history_shelf(2, 6), 1..2);
        assert_eq!(home_history_shelf(40, 6), 1..7);
    }

    #[test]
    fn an_empty_decoration_layout_leaves_the_window_buttons_to_the_desktop() {
        assert!(!decoration_layout_has_window_buttons(":"));
        assert!(!decoration_layout_has_window_buttons(""));
        assert!(!decoration_layout_has_window_buttons("icon:"));
        assert!(!decoration_layout_has_window_buttons("menu:appmenu"));
        assert!(decoration_layout_has_window_buttons(
            "icon:minimize,maximize,close"
        ));
        assert!(decoration_layout_has_window_buttons("close,minimize:"));
        assert!(decoration_layout_has_window_buttons(":close"));
    }
}

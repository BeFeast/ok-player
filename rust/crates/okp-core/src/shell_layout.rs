//! Portable sizing rules for the player shell: the drawer over the video, the Music grid,
//! the Now Playing page, the Home shelf and window-button ownership.
//!
//! The shells only measure the window and apply these numbers, so every platform shares
//! the same proportions and the rules can be tested without a display.

use std::ops::Range;

/// Narrowest Chapters / Up Next drawer.
pub const SIDE_PANEL_MIN_WIDTH: i32 = 316;

/// The Chapters / Up Next drawer width for a window `window_width` logical pixels wide.
/// The drawer takes 30% of a landscape window, between 340 and 520 pixels, so long
/// chapter titles get real width without covering most of the picture.
pub fn side_panel_width(window_width: i32) -> i32 {
    if window_width < 708 {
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

/// How the Home lead frames the item it offers to continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HomeHeroLayout {
    /// Height of the band.
    pub height: i32,
    /// The 16:9 artwork card beside the text; 0 by 0 when the page is too narrow for one.
    pub art_width: i32,
    pub art_height: i32,
}

/// The Home lead for a content area `content_width` wide in a window `window_height` tall.
///
/// The band takes 30% of the window's height, between 196 and 280 pixels, whether or not
/// the item has artwork: a poster that arrives a second after the page is shown appears
/// in its place and moves nothing below it. The artwork is a sharp 16:9 card beside the
/// text, never wider than 44% of the page; an item without artwork simply has no card.
pub fn home_hero_layout(content_width: i32, window_height: i32) -> HomeHeroLayout {
    let height = ((f64::from(window_height) * 0.30).round() as i32).clamp(196, 280);
    if content_width < 520 {
        return HomeHeroLayout {
            height,
            art_width: 0,
            art_height: 0,
        };
    }
    let mut art_height = height - 48;
    let mut art_width = art_height * 16 / 9;
    let cap = content_width * 44 / 100;
    if art_width > cap {
        art_width = cap;
        art_height = art_width * 9 / 16;
    }
    HomeHeroLayout {
        height,
        art_width,
        art_height,
    }
}

/// Which recent item leads Home: the one playing in this window, else the most recent one
/// that can be resumed, else the most recent. `resumable` is in recency order.
pub fn home_lead_index(active: Option<usize>, resumable: &[bool]) -> usize {
    active
        .filter(|index| *index < resumable.len())
        .or_else(|| resumable.iter().position(|resumable| *resumable))
        .unwrap_or(0)
}

/// The recent items listed under the lead, in recency order, without the lead itself.
pub fn home_recent_indices(total: usize, lead: usize, limit: usize) -> Vec<usize> {
    (0..total)
        .filter(|index| *index != lead)
        .take(limit)
        .collect()
}

/// Side margin of the first-run start page: a wide window keeps the block to 960 pixels.
pub fn start_page_margin(content_width: i32) -> i32 {
    ((content_width - 960) / 2).max(if content_width < 640 { 20 } else { 40 })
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

/// Columns of History rows in a page `content_width` wide. One long row across a wide
/// window puts the title and its state a screen apart; two columns keep them together.
pub fn history_row_columns(content_width: i32) -> i32 {
    if content_width >= 1180 { 2 } else { 1 }
}

/// Whether the empty Home puts its libraries beside the drop target instead of below it.
pub fn start_page_side_by_side(content_width: i32) -> bool {
    content_width >= 760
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
    fn the_home_lead_keeps_one_height_with_or_without_artwork() {
        let wide = home_hero_layout(1716, 1080);
        assert_eq!(wide.height, 280);
        assert_eq!((wide.art_width, wide.art_height), (412, 232));
        let compact = home_hero_layout(960, 540);
        assert_eq!(compact.height, 196);
        assert_eq!((compact.art_width, compact.art_height), (263, 148));
        // The card never takes more than 44% of the page from the text.
        let narrow = home_hero_layout(560, 900);
        assert_eq!(narrow.height, 270);
        assert_eq!((narrow.art_width, narrow.art_height), (246, 138));
        for width in 520..2600 {
            let layout = home_hero_layout(width, 720);
            assert!(
                layout.art_width * 100 <= width * 44,
                "{layout:?} at {width}"
            );
            assert!(
                layout.art_height + 48 <= layout.height,
                "{layout:?} at {width}"
            );
        }
        // Too narrow for a card: the band stays, the card goes.
        let tiny = home_hero_layout(400, 900);
        assert_eq!((tiny.height, tiny.art_width), (270, 0));
    }

    #[test]
    fn home_leads_with_what_is_playing_then_with_what_can_be_resumed() {
        assert_eq!(home_lead_index(None, &[false, true, true]), 1);
        assert_eq!(home_lead_index(Some(2), &[false, true, true]), 2);
        assert_eq!(home_lead_index(None, &[false, false]), 0);
        assert_eq!(home_lead_index(None, &[]), 0);
        // A stale index never points past the list.
        assert_eq!(home_lead_index(Some(9), &[true]), 0);
        assert_eq!(home_recent_indices(5, 1, 6), vec![0, 2, 3, 4]);
        assert_eq!(home_recent_indices(9, 0, 6), vec![1, 2, 3, 4, 5, 6]);
        assert!(home_recent_indices(1, 0, 6).is_empty());
        assert!(home_recent_indices(0, 0, 6).is_empty());
    }

    #[test]
    fn the_start_page_keeps_a_readable_measure_on_a_wide_window() {
        assert_eq!(start_page_margin(1716), 378);
        assert_eq!(start_page_margin(960), 40);
        assert_eq!(start_page_margin(600), 20);
        for width in [600, 960, 1280, 1716, 2560] {
            assert!(width - 2 * start_page_margin(width) <= 960.max(width - 80));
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
        assert!(!start_page_side_by_side(640));
        assert!(start_page_side_by_side(960));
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

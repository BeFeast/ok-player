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

#[cfg(test)]
mod tests {
    use super::*;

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

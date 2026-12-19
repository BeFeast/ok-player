//! Rules for the player's top strip, the docked video, Home, the first-run start page, History,
//! Now Playing and the drawer, loaded after the rest of the stylesheet so they settle the
//! earlier, more general rules.

pub(crate) const SHELL_CSS: &str = "
        /* ---- One frame: the player's top strip ------------------------------------ */
        /* Watching hides the browsing furniture: one way back, then what is playing. The
           strip is exactly as tall as its bar, so nothing below it loses its clicks. */
        .okp-window-chrome { min-height: 52px; }
        .okp-window-drag-zone { min-height: 52px; }
        .okp-player-window-controls { min-height: 52px; }
        .okp-root.has-video-scrim .okp-window-title-scrim,
        .okp-root.is-dark.has-video-scrim .okp-window-title-scrim {
            min-height: 52px;
            background: linear-gradient(to bottom, rgba(0, 0, 0, 0.68), rgba(0, 0, 0, 0.34) 58%, rgba(0, 0, 0, 0));
        }
        button.okp-player-browse-button {
            min-width: 34px; min-height: 34px; padding: 0; margin: 0 4px 0 0;
            border: none; border-radius: 999px; box-shadow: none;
            background: rgba(255, 255, 255, 0.12); color: #ffffff;
            transition: background-color 140ms ease, opacity 180ms ease, transform 180ms ease;
        }
        button.okp-player-browse-button:hover { background: rgba(255, 255, 255, 0.24); }
        button.okp-player-browse-button:active { background: rgba(255, 255, 255, 0.30); }
        button.okp-player-browse-button:focus-visible {
            outline: none; box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.85);
        }
        .okp-player-title { margin: 0 14px 0 6px; transition: opacity 180ms ease, transform 180ms ease; }
        .okp-player-title-text {
            color: #ffffff; font-size: 14px; font-weight: 650;
            text-shadow: 0 1px 3px rgba(0, 0, 0, 0.60);
        }
        .okp-player-title-detail {
            color: rgba(255, 255, 255, 0.84); font-size: 12.5px; font-weight: 500;
            text-shadow: 0 1px 3px rgba(0, 0, 0, 0.60);
        }
        button.okp-player-browse-button.is-hidden, .okp-player-title.is-hidden {
            opacity: 0; transform: translate(0, -10px);
        }
        /* The pin and any window buttons the desktop leaves to the player: quiet round
           buttons on the scrim, not a second toolbar. */
        .okp-root.is-dark.has-video-scrim .okp-player-transient-window-controls {
            margin: 9px 10px 9px 0; padding: 0; min-height: 34px;
            background: transparent; border: none; box-shadow: none;
        }
        .okp-root.has-video-scrim .okp-player-transient-window-controls button,
        .okp-root.has-video-scrim .okp-player-transient-window-controls button.okp-player-window-control {
            min-width: 34px; min-height: 34px; margin: 0 1px; border-radius: 999px; color: #ffffff;
        }
        .okp-root.is-dark.has-video-scrim button.okp-player-window-pin.is-selected {
            background: alpha(@okp_dark_accent, 0.30); color: #ffffff;
        }

        /* Chapters and Up Next drawer: a card as tall as its rows. */
        .okp-chapter-row .okp-up-next-file { font-size: 13.5px; }
        .okp-up-next-list row.okp-add-files-row { min-height: 42px; margin: 6px 8px 8px 8px; font-weight: 600; }
        .okp-root .okp-up-next-panel .okp-up-next-list row.okp-add-files-row,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row {
            border: 1px solid rgba(255, 255, 255, 0.12); border-radius: 10px;
            background: rgba(255, 255, 255, 0.05); color: @okp_dark_text;
        }
        .okp-root .okp-up-next-panel .okp-up-next-list row.okp-add-files-row:hover,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row:hover {
            background: rgba(255, 255, 255, 0.11); border-color: rgba(255, 255, 255, 0.22);
        }

        /* ---- The docked video ------------------------------------------------------ */
        .okp-video-dock { padding: 0; }
        .is-light .okp-video-dock { background: alpha(@okp_light_surface, 0.97); border-top: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-video-dock { background: alpha(@okp_dark_canvas, 0.96); border-top: 1px solid @okp_dark_border_subtle; }
        progressbar.okp-video-dock-progress { min-height: 3px; margin: 0; padding: 0; }
        progressbar.okp-video-dock-progress trough {
            min-height: 3px; border: none; border-radius: 0; box-shadow: none;
        }
        progressbar.okp-video-dock-progress progress {
            min-height: 3px; min-width: 0; margin: 0; border: none; border-radius: 0; box-shadow: none;
        }
        .is-light progressbar.okp-video-dock-progress trough { background: alpha(@okp_light_text, 0.10); }
        .is-dark progressbar.okp-video-dock-progress trough { background: alpha(@okp_dark_text, 0.12); }
        .is-light progressbar.okp-video-dock-progress progress { background: @okp_light_accent; }
        .is-dark progressbar.okp-video-dock-progress progress { background: @okp_dark_accent; }
        .okp-video-dock-row { padding: 6px 14px 6px 8px; }
        button.okp-video-dock-body {
            min-height: 48px; padding: 3px 10px 3px 6px; border: none; border-radius: 10px;
            background: transparent; box-shadow: none; transition: background-color 140ms ease;
        }
        .is-light button.okp-video-dock-body:hover { background: alpha(@okp_light_text, 0.05); }
        .is-dark button.okp-video-dock-body:hover { background: alpha(@okp_dark_text, 0.07); }
        .okp-video-dock-thumb { border-radius: 6px; }
        .is-light .okp-video-dock-thumb { background: alpha(@okp_light_accent, 0.10); color: @okp_light_link; }
        .is-dark .okp-video-dock-thumb { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_accent; }
        .okp-video-dock-title { font-size: 13.5px; font-weight: 650; }
        .okp-video-dock-detail { font-size: 12px; font-feature-settings: 'tnum'; }
        .is-light .okp-video-dock-title { color: @okp_light_text; }
        .is-dark .okp-video-dock-title { color: @okp_dark_text; }
        .is-light .okp-video-dock-detail { color: @okp_light_text_muted; }
        .is-dark .okp-video-dock-detail { color: @okp_dark_text_muted; }
        button.okp-video-dock-play {
            min-width: 38px; min-height: 38px; padding: 0; border: none; border-radius: 999px;
            box-shadow: none; transition: background-color 140ms ease;
        }
        .is-light button.okp-video-dock-play { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-dark button.okp-video-dock-play { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-light button.okp-video-dock-play:hover { background: @okp_light_accent_hover; }
        .is-dark button.okp-video-dock-play:hover { background: @okp_dark_accent_hover; }
        button.okp-video-dock-return {
            min-height: 34px; padding: 0 14px 0 12px; border-radius: 999px; box-shadow: none;
            background: transparent; font-size: 12.5px; font-weight: 650;
            transition: background-color 140ms ease;
        }
        .is-light button.okp-video-dock-return { border: 1px solid @okp_light_border_subtle; color: @okp_light_text; }
        .is-dark button.okp-video-dock-return { border: 1px solid alpha(@okp_dark_text, 0.18); color: @okp_dark_text; }
        .is-light button.okp-video-dock-return:hover { background: @okp_light_selected; }
        .is-dark button.okp-video-dock-return:hover { background: alpha(@okp_dark_text, 0.09); }

        /* ---- Home ------------------------------------------------------------------ */
        .okp-home-page { padding: 48px 24px 28px 24px; }

        /* The lead: one thing to go back to, as a card under the navigation strip. */
        .okp-lead { border-radius: 16px; }
        .is-light .okp-lead { border: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-lead { border: 1px solid alpha(@okp_dark_text, 0.09); }
        .is-light .okp-lead-backdrop {
            background: linear-gradient(115deg, @okp_light_hero_art_a 0%, @okp_light_hero_art_c 72%);
        }
        .is-dark .okp-lead-backdrop {
            background: linear-gradient(115deg, @okp_dark_hero_art_b 0%, @okp_dark_hero_art_a 72%);
        }
        picture.okp-lead-ambient { filter: blur(34px) saturate(1.25); opacity: 0.50; }
        .is-light .okp-lead.has-art .okp-lead-scrim {
            background: linear-gradient(90deg, alpha(@okp_light_canvas, 0.93) 0%, alpha(@okp_light_canvas, 0.78) 46%, alpha(@okp_light_canvas, 0.30) 100%);
        }
        .is-dark .okp-lead.has-art .okp-lead-scrim {
            background: linear-gradient(90deg, alpha(@okp_dark_canvas, 0.92) 0%, alpha(@okp_dark_canvas, 0.72) 46%, alpha(@okp_dark_canvas, 0.28) 100%);
        }
        .okp-lead-row { padding: 18px 24px 18px 26px; }
        .okp-lead-eyebrow { font-size: 11px; font-weight: 750; letter-spacing: 0.08em; }
        .is-light .okp-lead-eyebrow { color: @okp_light_link; }
        .is-dark .okp-lead-eyebrow { color: @okp_dark_accent; }
        .is-light .okp-lead.is-active .okp-lead-eyebrow { color: @okp_light_success; }
        .is-dark .okp-lead.is-active .okp-lead-eyebrow { color: @okp_dark_success; }
        .okp-lead-title { font-size: 24px; font-weight: 750; letter-spacing: -0.01em; }
        .okp-lead-meta { font-size: 13px; }
        .okp-lead-state { font-size: 12.5px; font-weight: 650; font-feature-settings: 'tnum'; }
        .is-light .okp-lead-title { color: @okp_light_text; }
        .is-dark .okp-lead-title { color: @okp_dark_text; }
        .is-light .okp-lead-meta, .is-light .okp-lead-state { color: @okp_light_text_muted; }
        .is-dark .okp-lead-meta, .is-dark .okp-lead-state { color: @okp_dark_text_muted; }
        progressbar.okp-lead-progress trough {
            min-height: 4px; border: none; border-radius: 999px; box-shadow: none;
        }
        progressbar.okp-lead-progress progress {
            min-height: 4px; min-width: 0; margin: 0; border: none; border-radius: 999px; box-shadow: none;
        }
        .is-light progressbar.okp-lead-progress trough { background: alpha(@okp_light_text, 0.14); }
        .is-dark progressbar.okp-lead-progress trough { background: alpha(@okp_dark_text, 0.18); }
        .is-light progressbar.okp-lead-progress progress { background: @okp_light_accent; }
        .is-dark progressbar.okp-lead-progress progress { background: @okp_dark_accent; }
        .okp-lead-actions { margin-top: 6px; }
        button.okp-lead-primary {
            min-height: 36px; padding: 0 18px 0 14px; border: none; border-radius: 999px;
            box-shadow: none; font-size: 13.5px; font-weight: 650;
            transition: background-color 140ms ease;
        }
        .is-light button.okp-lead-primary { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-dark button.okp-lead-primary { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-light button.okp-lead-primary:hover { background: @okp_light_accent_hover; }
        .is-dark button.okp-lead-primary:hover { background: @okp_dark_accent_hover; }
        .is-light button.okp-lead-primary:focus-visible { outline: none; box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.70); }
        .is-dark button.okp-lead-primary:focus-visible { outline: none; box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.80); }
        menubutton.okp-lead-more > button {
            min-width: 36px; min-height: 36px; padding: 0; border: none; border-radius: 999px;
            box-shadow: none; transition: background-color 140ms ease;
        }
        .is-light menubutton.okp-lead-more > button { background: alpha(@okp_light_text, 0.07); color: @okp_light_text; }
        .is-dark menubutton.okp-lead-more > button { background: alpha(@okp_dark_text, 0.10); color: @okp_dark_text; }
        .is-light menubutton.okp-lead-more > button:hover { background: alpha(@okp_light_text, 0.13); }
        .is-dark menubutton.okp-lead-more > button:hover { background: alpha(@okp_dark_text, 0.17); }
        .okp-lead-art { border-radius: 12px; box-shadow: 0 10px 26px rgba(0, 0, 0, 0.30); }
        .okp-lead-detail-title { font-size: 13px; font-weight: 650; padding: 4px 10px 0 10px; }
        .okp-lead-detail-path { font-size: 12px; padding: 0 10px 6px 10px; opacity: 0.72; }

        /* Recently played: compact rows, so an item without a picture costs a glyph. */
        .okp-home-section { margin-top: 20px; }
        .okp-home-section-title { font-size: 15px; font-weight: 700; padding-left: 6px; }
        .is-light .okp-home-section-title { color: @okp_light_text; }
        .is-dark .okp-home-section-title { color: @okp_dark_text; }
        button.okp-home-section-link {
            min-height: 26px; padding: 0 10px; border: none; border-radius: 8px;
            background: transparent; box-shadow: none; font-size: 12.5px; font-weight: 600;
        }
        .is-light button.okp-home-section-link { color: @okp_light_link; }
        .is-dark button.okp-home-section-link { color: @okp_dark_accent; }
        .is-light button.okp-home-section-link:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-home-section-link:hover { background: alpha(@okp_dark_text, 0.08); }
        flowbox.okp-recent-tiles, flowbox.okp-recent-tiles > flowboxchild,
        flowbox.okp-history-rows, flowbox.okp-history-rows > flowboxchild {
            background: transparent; padding: 0; border: none; outline: none;
        }
        button.okp-recent-tile {
            min-height: 0; padding: 6px 10px 6px 6px; border: none; border-radius: 12px;
            background: transparent; box-shadow: none; transition: background-color 140ms ease;
        }
        .is-light button.okp-recent-tile:hover { background: alpha(@okp_light_text, 0.05); }
        .is-dark button.okp-recent-tile:hover { background: alpha(@okp_dark_text, 0.07); }
        .is-light button.okp-recent-tile:focus-visible { outline: none; box-shadow: inset 0 0 0 2px alpha(@okp_light_focus, 0.70); }
        .is-dark button.okp-recent-tile:focus-visible { outline: none; box-shadow: inset 0 0 0 2px alpha(@okp_dark_focus, 0.80); }
        .okp-recent-tile-title { font-size: 13.5px; font-weight: 600; }
        .okp-recent-tile-meta { font-size: 12px; font-feature-settings: 'tnum'; }
        .is-light .okp-recent-tile-title { color: @okp_light_text; }
        .is-dark .okp-recent-tile-title { color: @okp_dark_text; }
        .is-light .okp-recent-tile-meta { color: @okp_light_text_muted; }
        .is-dark .okp-recent-tile-meta { color: @okp_dark_text_muted; }

        /* A picture, or an honest small glyph where there is none. */
        .okp-media-thumb { border-radius: 8px; }
        .is-light .okp-media-thumb { background: alpha(@okp_light_accent, 0.10); }
        .is-dark .okp-media-thumb { background: alpha(@okp_dark_text, 0.08); }
        .okp-media-thumb.has-art { background: #000000; }
        .is-light .okp-media-thumb-glyph { color: alpha(@okp_light_link, 0.78); }
        .is-dark .okp-media-thumb-glyph { color: alpha(@okp_dark_text, 0.62); }
        .is-light .okp-media-thumb.is-missing { background: alpha(@okp_light_warning, 0.12); }
        .is-dark .okp-media-thumb.is-missing { background: alpha(@okp_dark_warning, 0.12); }
        .is-light .okp-media-thumb.is-missing .okp-media-thumb-glyph { color: @okp_light_warning; }
        .is-dark .okp-media-thumb.is-missing .okp-media-thumb-glyph { color: @okp_dark_warning; }
        .okp-media-thumb.is-finished picture { opacity: 0.62; }
        progressbar.okp-media-thumb-progress { min-height: 3px; margin: 0; padding: 0; }
        progressbar.okp-media-thumb-progress trough {
            min-height: 3px; border: none; border-radius: 0; box-shadow: none; background: rgba(0, 0, 0, 0.42);
        }
        progressbar.okp-media-thumb-progress progress {
            min-height: 3px; min-width: 0; margin: 0; border: none; border-radius: 0; box-shadow: none;
        }
        .is-light progressbar.okp-media-thumb-progress progress { background: @okp_light_accent; }
        .is-dark progressbar.okp-media-thumb-progress progress { background: @okp_dark_accent; }
        /* Covers view: a card without a picture is a tinted tile, not a blank frame. */
        .is-light .okp-history-cover-grid .okp-history-thumbnail-placeholder {
            background: alpha(@okp_light_accent, 0.10); border: none;
        }
        .is-dark .okp-history-cover-grid .okp-history-thumbnail-placeholder {
            background: alpha(@okp_dark_text, 0.08); border: none;
        }
        .is-light .okp-history-cover-grid .okp-history-thumbnail-icon { color: alpha(@okp_light_link, 0.78); }
        .is-dark .okp-history-cover-grid .okp-history-thumbnail-icon { color: alpha(@okp_dark_text, 0.62); }

        /* ---- First run: one place to drop or open something ------------------------- */
        .okp-start { padding: 56px 0 32px 0; }
        .okp-start-drop { padding: 26px 28px 26px 28px; border-radius: 18px; border-width: 1.5px; border-style: dashed; }
        .is-light .okp-start-drop { background: @okp_light_surface; border-color: alpha(@okp_light_accent, 0.38); }
        .is-dark .okp-start-drop { background: alpha(@okp_dark_text, 0.04); border-color: alpha(@okp_dark_accent, 0.38); }
        .is-light .okp-empty-surface.is-drop-target .okp-start-drop {
            border-style: solid; border-color: @okp_light_accent; background: alpha(@okp_light_accent, 0.10);
        }
        .is-dark .okp-empty-surface.is-drop-target .okp-start-drop {
            border-style: solid; border-color: @okp_dark_accent; background: alpha(@okp_dark_accent, 0.14);
        }
        .okp-start-mark { margin-bottom: 16px; }
        .okp-start-title { font-size: 24px; font-weight: 750; letter-spacing: -0.01em; }
        .okp-start-copy { font-size: 14px; margin-top: 4px; }
        .is-light .okp-start-title { color: @okp_light_text; }
        .is-dark .okp-start-title { color: @okp_dark_text; }
        .is-light .okp-start-copy { color: @okp_light_text_muted; }
        .is-dark .okp-start-copy { color: @okp_dark_text_muted; }
        .okp-start-buttons { margin-top: 20px; }
        button.okp-start-primary, button.okp-start-secondary {
            min-height: 38px; padding: 0 18px 0 14px; border-radius: 999px; box-shadow: none;
            font-size: 13.5px; font-weight: 650; transition: background-color 140ms ease, border-color 140ms ease;
        }
        button.okp-start-primary { border: none; }
        .is-light button.okp-start-primary { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-dark button.okp-start-primary { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-light button.okp-start-primary:hover { background: @okp_light_accent_hover; }
        .is-dark button.okp-start-primary:hover { background: @okp_dark_accent_hover; }
        .is-light button.okp-start-secondary { background: transparent; border: 1px solid alpha(@okp_light_accent, 0.42); color: @okp_light_link; }
        .is-dark button.okp-start-secondary { background: transparent; border: 1px solid alpha(@okp_dark_accent, 0.46); color: @okp_dark_accent; }
        .is-light button.okp-start-secondary:hover { background: alpha(@okp_light_accent, 0.08); }
        .is-dark button.okp-start-secondary:hover { background: alpha(@okp_dark_accent, 0.12); }
        .is-light button.okp-start-primary:focus-visible, .is-light button.okp-start-secondary:focus-visible,
        .is-light button.okp-start-library:focus-visible { outline: none; box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.70); }
        .is-dark button.okp-start-primary:focus-visible, .is-dark button.okp-start-secondary:focus-visible,
        .is-dark button.okp-start-library:focus-visible { outline: none; box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.80); }
        .okp-start-libraries { min-width: 288px; }
        .okp-start-caption { font-size: 11px; font-weight: 750; letter-spacing: 0.08em; padding: 0 0 4px 6px; }
        .is-light .okp-start-caption { color: @okp_light_text_muted; }
        .is-dark .okp-start-caption { color: @okp_dark_text_muted; }
        button.okp-start-library {
            padding: 10px 12px; border-radius: 14px; box-shadow: none;
            transition: background-color 140ms ease, border-color 140ms ease;
        }
        .is-light button.okp-start-library { background: @okp_light_surface; border: 1px solid @okp_light_border_subtle; }
        .is-dark button.okp-start-library { background: alpha(@okp_dark_text, 0.045); border: 1px solid alpha(@okp_dark_text, 0.09); }
        .is-light button.okp-start-library:hover { background: alpha(@okp_light_accent, 0.06); border-color: alpha(@okp_light_accent, 0.42); }
        .is-dark button.okp-start-library:hover { background: alpha(@okp_dark_accent, 0.10); border-color: alpha(@okp_dark_accent, 0.42); }
        .okp-start-library-icon { border-radius: 10px; }
        .is-light .okp-start-library-icon { background: alpha(@okp_light_accent, 0.12); color: @okp_light_link; }
        .is-dark .okp-start-library-icon { background: alpha(@okp_dark_accent, 0.16); color: @okp_dark_accent; }
        .okp-start-library-title { font-size: 14px; font-weight: 650; }
        .okp-start-library-detail { font-size: 12.5px; }
        .is-light .okp-start-library-title { color: @okp_light_text; }
        .is-dark .okp-start-library-title { color: @okp_dark_text; }
        .is-light .okp-start-library-detail, .is-light .okp-start-library-chevron { color: @okp_light_text_muted; }
        .is-dark .okp-start-library-detail, .is-dark .okp-start-library-chevron { color: @okp_dark_text_muted; }
        .okp-start-keys { padding-left: 6px; }
        .okp-start-key {
            min-width: 10px; padding: 1px 7px; border-radius: 6px; font-size: 11.5px; font-weight: 650;
        }
        .is-light .okp-start-key { background: @okp_light_surface; border: 1px solid @okp_light_border_subtle; color: @okp_light_text; }
        .is-dark .okp-start-key { background: alpha(@okp_dark_text, 0.06); border: 1px solid alpha(@okp_dark_text, 0.14); color: @okp_dark_text; }
        .okp-start-key-action { font-size: 12px; }
        .is-light .okp-start-key-action { color: @okp_light_text_muted; }
        .is-dark .okp-start-key-action { color: @okp_dark_text_muted; }
        .okp-start-movies { margin-top: 8px; }

        /* ---- Navigation: the two ways in lead it ------------------------------------ */
        button.okp-studio-sidebar-row.okp-studio-sidebar-open { font-weight: 650; }
        .is-light button.okp-studio-sidebar-row.okp-studio-sidebar-open { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-dark button.okp-studio-sidebar-row.okp-studio-sidebar-open { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-light button.okp-studio-sidebar-row.okp-studio-sidebar-open:hover { background: @okp_light_accent_hover; }
        .is-dark button.okp-studio-sidebar-row.okp-studio-sidebar-open:hover { background: @okp_dark_accent_hover; }
        .is-light button.okp-studio-sidebar-row.okp-studio-sidebar-open.is-secondary {
            background: transparent; color: @okp_light_link; box-shadow: inset 0 0 0 1px alpha(@okp_light_accent, 0.40);
        }
        .is-dark button.okp-studio-sidebar-row.okp-studio-sidebar-open.is-secondary {
            background: transparent; color: @okp_dark_accent; box-shadow: inset 0 0 0 1px alpha(@okp_dark_accent, 0.42);
        }
        .is-light button.okp-studio-sidebar-row.okp-studio-sidebar-open.is-secondary:hover { background: alpha(@okp_light_accent, 0.08); }
        .is-dark button.okp-studio-sidebar-row.okp-studio-sidebar-open.is-secondary:hover { background: alpha(@okp_dark_accent, 0.12); }
        .okp-studio-sidebar-section { padding-top: 16px; }
        menubutton.okp-browse-menu-button > button { min-height: 30px; padding: 0 10px 0 10px; border-radius: 999px; }
        .is-light menubutton.okp-browse-menu-button > button { background: alpha(@okp_light_accent, 0.12); color: @okp_light_link; }
        .is-dark menubutton.okp-browse-menu-button > button { background: alpha(@okp_dark_accent, 0.16); color: @okp_dark_accent; }
        .is-light menubutton.okp-browse-menu-button > button:hover { background: alpha(@okp_light_accent, 0.20); }
        .is-dark menubutton.okp-browse-menu-button > button:hover { background: alpha(@okp_dark_accent, 0.26); }

        /* ---- History ---------------------------------------------------------------- */
        .okp-history-page { padding: 50px 26px 32px; }
        .okp-history-subtitle { margin-top: 0; font-size: 12px; }
        button.okp-history-row { padding: 6px 8px 6px 6px; border-radius: 12px; }
        .okp-history-row-title { font-size: 13.5px; font-weight: 600; }
        .okp-history-row-location, .okp-history-row-when,
        .okp-history-progress-label, .okp-history-barely-label { font-size: 12px; }

        /* An empty History. */
        .okp-history-empty-page { padding: 8px 0 40px 0; }
        .okp-history-state-card.is-roomy {
            margin: 56px 0 28px 0; padding: 0; min-width: 0;
            background: transparent; border: none;
        }
        .okp-history-state-card.is-roomy .okp-history-state-icon-wrap {
            min-width: 72px; min-height: 72px; border-radius: 20px;
        }
        .okp-history-state-card.is-roomy image { -gtk-icon-size: 30px; }
        .okp-history-state-card.is-roomy .okp-history-state-title { font-size: 22px; font-weight: 700; }
        .okp-history-state-card.is-roomy .okp-history-state-body { font-size: 14px; }

        /* Now Playing: the artwork's colours as a wash, the artwork and its text. */
        .okp-now-backdrop { opacity: 0.62; filter: blur(28px) saturate(1.15); }
        .is-light .okp-now-backdrop { opacity: 0.30; }
        .is-dark .okp-now-scrim {
            background: linear-gradient(to bottom, alpha(@okp_dark_canvas, 0.30), alpha(@okp_dark_canvas, 0.62) 72%, @okp_dark_canvas);
        }
        .is-light .okp-now-scrim {
            background: linear-gradient(to bottom, alpha(@okp_light_canvas, 0.38), alpha(@okp_light_canvas, 0.66) 72%, @okp_light_canvas);
        }
        .okp-now-spread .okp-now-art { margin-bottom: 0; border-radius: 16px; box-shadow: 0 22px 60px rgba(0, 0, 0, 0.34); }
        .okp-now-eyebrow { font-size: 11.5px; font-weight: 700; letter-spacing: 0.08em; margin-bottom: 10px; }
        .okp-now-text .okp-now-title { font-size: 34px; line-height: 1.15; margin-bottom: 10px; }
        .okp-now-text .okp-now-artist { font-size: 18px; margin-bottom: 4px; }
        .okp-now-text button.okp-now-album-link { padding: 4px 0; font-size: 14px; }
        .okp-now-next-heading { font-size: 11.5px; font-weight: 700; letter-spacing: 0.08em; margin: 26px 0 6px 0; }
        button.okp-now-next-row {
            min-height: 38px; padding: 0 10px 0 0; margin: 0 0 2px 0; border: none; border-radius: 8px;
            background: transparent; box-shadow: none; transition: background-color 140ms ease;
        }
        .okp-now-next-more { font-size: 12.5px; margin-top: 8px; }
        .is-dark .okp-now-eyebrow, .is-dark .okp-now-next-heading { color: @okp_dark_accent; }
        .is-light .okp-now-eyebrow, .is-light .okp-now-next-heading { color: @okp_light_link; }
        .is-dark .okp-now-text .okp-now-artist { color: alpha(@okp_dark_text, 0.86); }
        .is-light .okp-now-text .okp-now-artist { color: alpha(@okp_light_text, 0.80); }
        .is-dark .okp-now-next-more { color: @okp_dark_text_muted; }
        .is-light .okp-now-next-more { color: @okp_light_text_muted; }
        .is-dark button.okp-now-next-row:hover { background: alpha(@okp_dark_text, 0.07); }
        .is-light button.okp-now-next-row:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-now-next-row .okp-music-track-title { color: @okp_dark_text; }
        .is-light button.okp-now-next-row .okp-music-track-title { color: @okp_light_text; }

        /* The album hero keeps its cover as a soft field instead of a faint copy of the art. */
        .okp-music-hero-backdrop { filter: blur(40px); opacity: 0.34; }

        /* Two-line queue titles get room above and below. */
        button.okp-music-queue-row { padding-top: 5px; padding-bottom: 5px; }

        /* Settings framed by the desktop: the rail opens with its own heading. */
        .okp-settings-rail-heading { font-size: 17px; font-weight: 700; padding: 2px 6px 12px 6px; }
        window.okp-settings-window.is-dark .okp-settings-rail-heading { color: @okp_dark_text; }
        window.okp-settings-window.is-light .okp-settings-rail-heading { color: @okp_light_text; }
        window.okp-settings-window.is-desktop-framed .okp-settings-rail { padding-top: 16px; }

        /* ---- Browse top bar: one quiet 48px row (single definition per selector) --- */
        .okp-topbar {
            min-height: 48px;
            padding: 0 18px;
            border-bottom: 1px solid transparent;
            transition: background-color 140ms ease, border-color 140ms ease;
        }
        .is-light .okp-topbar { background: @okp_light_canvas; color: @okp_light_text; }
        .is-dark .okp-topbar { background: @okp_dark_canvas; color: @okp_dark_text; }
        .okp-topbar.is-narrow { padding: 0 12px; }
        .is-light .okp-topbar.is-over-lead {
            background: linear-gradient(to bottom, alpha(@okp_light_canvas, 0.78), alpha(@okp_light_canvas, 0.0));
            border-bottom-color: transparent;
        }
        .is-dark .okp-topbar.is-over-lead {
            background: linear-gradient(to bottom, alpha(@okp_dark_canvas, 0.72), alpha(@okp_dark_canvas, 0.0));
            border-bottom-color: transparent;
        }
        .is-light .okp-topbar.is-scrolled { border-bottom-color: @okp_light_border_subtle; }
        .is-dark .okp-topbar.is-scrolled { border-bottom-color: @okp_dark_border_subtle; }

        .okp-topbar-tabs { margin: 0; padding: 0; }
        button.okp-topbar-tab {
            min-height: 46px;
            min-width: 0;
            padding: 2px 0 0 0;
            margin: 0;
            border: none;
            border-bottom: 2px solid transparent;
            border-radius: 0;
            background: transparent;
            box-shadow: none;
            font-size: 14px;
            font-weight: 500;
            transition: color 120ms ease, border-color 120ms ease;
        }
        .is-light button.okp-topbar-tab { color: @okp_light_text_muted; }
        .is-dark button.okp-topbar-tab { color: @okp_dark_text_muted; }
        .is-light button.okp-topbar-tab:hover { color: @okp_light_text; }
        .is-dark button.okp-topbar-tab:hover { color: @okp_dark_text; }
        .is-light button.okp-topbar-tab.is-selected {
            color: @okp_light_text;
            font-weight: 600;
            border-bottom-color: @okp_light_accent;
        }
        .is-dark button.okp-topbar-tab.is-selected {
            color: @okp_dark_text;
            font-weight: 600;
            border-bottom-color: @okp_dark_accent;
        }
        button.okp-topbar-tab:focus-visible {
            outline: 2px solid @okp_light_focus;
            outline-offset: -4px;
            border-radius: 4px;
        }

        menubutton.okp-topbar-fold > button {
            min-height: 32px;
            min-width: 0;
            padding: 0 8px;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            font-size: 14px;
            font-weight: 600;
        }
        .is-light menubutton.okp-topbar-fold > button { color: @okp_light_text; }
        .is-dark menubutton.okp-topbar-fold > button { color: @okp_dark_text; }
        .is-light menubutton.okp-topbar-fold > button:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark menubutton.okp-topbar-fold > button:hover { background: alpha(@okp_dark_text, 0.08); }

        button.okp-topbar-private {
            min-height: 26px;
            padding: 0 10px;
            border: none;
            border-radius: 999px;
            box-shadow: none;
            font-size: 12px;
            font-weight: 600;
            transition: background-color 120ms ease;
        }
        .is-light button.okp-topbar-private {
            background: alpha(@okp_light_accent, 0.11);
            color: @okp_light_link;
        }
        .is-dark button.okp-topbar-private {
            background: alpha(@okp_dark_accent, 0.18);
            color: @okp_dark_accent;
        }
        .is-light button.okp-topbar-private:hover { background: alpha(@okp_light_accent, 0.18); }
        .is-dark button.okp-topbar-private:hover { background: alpha(@okp_dark_accent, 0.26); }

        .okp-now-chip {
            min-height: 32px;
            padding: 2px 4px 2px 4px;
            border-radius: 999px;
            border: 1px solid transparent;
        }
        .is-light .okp-now-chip {
            background: alpha(@okp_light_text, 0.055);
            border-color: @okp_light_border_subtle;
        }
        .is-dark .okp-now-chip {
            background: alpha(@okp_dark_text, 0.08);
            border-color: @okp_dark_border_subtle;
        }
        button.okp-now-chip-body {
            min-height: 28px;
            padding: 0 6px 0 2px;
            border: none;
            border-radius: 999px;
            background: transparent;
            box-shadow: none;
        }
        .okp-now-chip-art { border-radius: 6px; }
        .is-light .okp-now-chip-art { background: alpha(@okp_light_text, 0.08); color: @okp_light_text_muted; }
        .is-dark .okp-now-chip-art { background: alpha(@okp_dark_text, 0.10); color: @okp_dark_text_muted; }
        .okp-now-chip-title { font-size: 12.5px; font-weight: 600; }
        .okp-now-chip-time { font-size: 11.5px; font-variant-numeric: tabular-nums; }
        .is-light .okp-now-chip-title { color: @okp_light_text; }
        .is-dark .okp-now-chip-title { color: @okp_dark_text; }
        .is-light .okp-now-chip-time { color: @okp_light_text_muted; }
        .is-dark .okp-now-chip-time { color: @okp_dark_text_muted; }
        button.okp-now-chip-play {
            min-width: 26px;
            min-height: 26px;
            padding: 0;
            border: none;
            border-radius: 999px;
            background: transparent;
            box-shadow: none;
        }
        .is-light button.okp-now-chip-play { color: @okp_light_text; }
        .is-dark button.okp-now-chip-play { color: @okp_dark_text; }
        .is-light button.okp-now-chip-play:hover { background: alpha(@okp_light_text, 0.08); }
        .is-dark button.okp-now-chip-play:hover { background: alpha(@okp_dark_text, 0.12); }

        entry.okp-command-field {
            min-height: 32px;
            padding: 0 10px;
            border-radius: 8px;
            border: 1px solid transparent;
            box-shadow: none;
            font-size: 12.5px;
            transition: background-color 120ms ease, border-color 120ms ease;
        }
        .is-light entry.okp-command-field {
            background: alpha(@okp_light_text, 0.05);
            border-color: @okp_light_border_subtle;
            color: @okp_light_text;
        }
        .is-dark entry.okp-command-field {
            background: alpha(@okp_dark_text, 0.07);
            border-color: @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        .is-light entry.okp-command-field:focus-within {
            background: @okp_light_surface;
            border-color: @okp_light_accent;
        }
        .is-dark entry.okp-command-field:focus-within {
            background: @okp_dark_surface_raised;
            border-color: @okp_dark_accent;
        }
        .okp-command-hint {
            font-size: 10.5px;
            font-weight: 600;
            padding: 1px 5px;
            border-radius: 4px;
            border: 1px solid transparent;
        }
        .is-light .okp-command-hint {
            color: @okp_light_text_muted;
            border-color: @okp_light_border_subtle;
        }
        .is-dark .okp-command-hint {
            color: @okp_dark_text_muted;
            border-color: @okp_dark_border_subtle;
        }

        .okp-command-results {
            padding: 6px;
            border-radius: 12px;
            border: 1px solid transparent;
            box-shadow: 0 14px 36px rgba(0, 0, 0, 0.24);
        }
        .is-light .okp-command-results {
            background: @okp_light_surface;
            border-color: @okp_light_border_subtle;
        }
        .is-dark .okp-command-results {
            background: @okp_dark_surface_raised;
            border-color: @okp_dark_border_subtle;
        }
        button.okp-command-row {
            min-height: 40px;
            padding: 6px 10px;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
        }
        .is-light button.okp-command-row:hover,
        .is-light button.okp-command-row.is-selected { background: alpha(@okp_light_accent, 0.10); }
        .is-dark button.okp-command-row:hover,
        .is-dark button.okp-command-row.is-selected { background: alpha(@okp_dark_accent, 0.18); }
        .okp-command-row-icon { border-radius: 6px; }
        .is-light .okp-command-row-icon { background: alpha(@okp_light_text, 0.06); color: @okp_light_text_muted; }
        .is-dark .okp-command-row-icon { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_text_muted; }
        .okp-command-row-title { font-size: 13px; font-weight: 600; }
        .okp-command-row-detail { font-size: 11.5px; }
        .okp-command-row-hint { font-size: 11px; font-weight: 500; }
        .is-light .okp-command-row-title { color: @okp_light_text; }
        .is-dark .okp-command-row-title { color: @okp_dark_text; }
        .is-light .okp-command-row-detail,
        .is-light .okp-command-row-hint { color: @okp_light_text_muted; }
        .is-dark .okp-command-row-detail,
        .is-dark .okp-command-row-hint { color: @okp_dark_text_muted; }

        button.okp-topbar-icon,
        menubutton.okp-topbar-more > button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            transition: background-color 120ms ease;
        }
        .is-light button.okp-topbar-icon,
        .is-light menubutton.okp-topbar-more > button { color: @okp_light_text_muted; }
        .is-dark button.okp-topbar-icon,
        .is-dark menubutton.okp-topbar-more > button { color: @okp_dark_text_muted; }
        .is-light button.okp-topbar-icon:hover,
        .is-light menubutton.okp-topbar-more > button:hover {
            background: alpha(@okp_light_text, 0.06);
            color: @okp_light_text;
        }
        .is-dark button.okp-topbar-icon:hover,
        .is-dark menubutton.okp-topbar-more > button:hover {
            background: alpha(@okp_dark_text, 0.08);
            color: @okp_dark_text;
        }

        .okp-topbar-menu { min-width: 220px; padding: 4px; }
        button.okp-topbar-menu-row {
            min-height: 32px;
            padding: 4px 10px;
            border: none;
            border-radius: 7px;
            background: transparent;
            box-shadow: none;
            font-size: 13px;
            font-weight: 500;
        }
        .is-light button.okp-topbar-menu-row { color: @okp_light_text; }
        .is-dark button.okp-topbar-menu-row { color: @okp_dark_text; }
        .is-light button.okp-topbar-menu-row:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-topbar-menu-row:hover { background: alpha(@okp_dark_text, 0.08); }
        .okp-topbar-menu-hint { font-size: 11.5px; }
        .is-light .okp-topbar-menu-hint { color: @okp_light_text_muted; }
        .is-dark .okp-topbar-menu-hint { color: @okp_dark_text_muted; }

        .okp-drop-overlay { padding: 24px; }
        .is-light .okp-drop-overlay { background: alpha(@okp_light_canvas, 0.88); }
        .is-dark .okp-drop-overlay { background: alpha(@okp_dark_canvas, 0.86); }
        .okp-drop-overlay-card {
            padding: 28px 36px;
            border-radius: 16px;
            border: 2px dashed transparent;
        }
        .is-light .okp-drop-overlay-card {
            background: @okp_light_surface;
            border-color: @okp_light_accent;
            color: @okp_light_text;
        }
        .is-dark .okp-drop-overlay-card {
            background: @okp_dark_surface_raised;
            border-color: @okp_dark_accent;
            color: @okp_dark_text;
        }
        .okp-drop-overlay-title { font-size: 16px; font-weight: 650; }
";

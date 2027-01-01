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
            outline: none; box-shadow: 0 0 0 2px alpha(@okp_stage_accent_fg, 0.85);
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
            background: alpha(@okp_stage_accent_fg, 0.30); color: #ffffff;
        }

        /* Chapters and Up Next drawer: a card as tall as its rows. */
        /* The padding keeps a leading T or W inside the label: without it the left arm
           of the first letter is cut off. */
        .okp-chapter-row .okp-up-next-file { font-size: 13.5px; padding: 0 2px; }
        /* The drawer's two pages as two words, the one shown underlined like a bar tab. */
        .okp-side-panel-tabs { margin: 0 0 0 6px; padding: 0; background: transparent; }
        button.okp-side-panel-tab {
            min-height: 34px; min-width: 0; padding: 2px 0 0 0; margin: 0;
            border: none; border-bottom: 2px solid transparent; border-radius: 0;
            background: transparent; box-shadow: none; font-size: 13.5px; font-weight: 600;
            transition: color 120ms ease, border-color 120ms ease;
        }
        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-tab { color: @okp_light_text_muted; }
        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-tab { color: rgba(255, 255, 255, 0.62); }
        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-tab:hover { color: @okp_light_text; }
        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-tab:hover { color: #ffffff; }
        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-tab.is-selected {
            color: @okp_light_text; border-bottom-color: @okp_light_accent;
        }
        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-tab.is-selected {
            color: #ffffff; border-bottom-color: @okp_stage_accent_fg;
        }
        button.okp-side-panel-tab:focus-visible { outline: none; box-shadow: inset 0 -2px 0 0 alpha(@okp_stage_accent_fg, 0.9); }
        .okp-up-next-list row.okp-add-files-row { background: rgba(255, 255, 255, 0.44); border-style: dashed; border-color: alpha(@okp_light_accent, 0.42); color: @okp_light_link; min-height: 42px; margin: 6px 8px 8px 8px; font-weight: 600; }
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row { border-color: alpha(@okp_stage_accent_fg, 0.36); border: 1px solid rgba(255, 255, 255, 0.12); border-radius: 10px; background: rgba(255, 255, 255, 0.05); color: @okp_dark_text; }
        .okp-root .okp-up-next-panel .okp-up-next-list row.okp-add-files-row {
            border: 1px solid rgba(255, 255, 255, 0.12); border-radius: 10px;
            background: rgba(255, 255, 255, 0.05); color: @okp_dark_text;
        }
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row:hover { background: rgba(255, 255, 255, 0.11); border-color: rgba(255, 255, 255, 0.22); }
        .okp-root .okp-up-next-panel .okp-up-next-list row.okp-add-files-row:hover {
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
        .is-dark .okp-video-dock-thumb { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_accent_fg; }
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
        .okp-home-page { padding: 60px 24px 32px 24px; }
        .okp-home-page.is-narrow { padding: 56px 16px 28px 16px; }

        /* The lead: the film or album to go back to. A still fills the band behind its
           text; a cover is a card beside it; nothing to show is a glyph on a tile. */
        .okp-lead { border-radius: 16px; }
        .is-light .okp-lead { background: @okp_light_surface; border: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-lead { background: alpha(@okp_dark_text, 0.045); border: 1px solid alpha(@okp_dark_text, 0.09); }
        picture.okp-lead-ambient { filter: blur(42px) saturate(1.2); opacity: 0.50; }
        .is-light picture.okp-lead-ambient { opacity: 0.34; }
        /* A still is photography in every theme: one dark eased scrim under light text, so
           a bright frame never washes out the title or the button (a light-theme scrim did). */
        .okp-lead.has-art .okp-lead-scrim {
            background-image:
                linear-gradient(180deg, rgba(0, 0, 0, 0.08) 0%, rgba(0, 0, 0, 0.34) 45%, rgba(0, 0, 0, 0.72) 78%, rgba(0, 0, 0, 0.88) 100%),
                linear-gradient(90deg, rgba(0, 0, 0, 0.40) 0%, rgba(0, 0, 0, 0.0) 62%);
        }
        .okp-lead.has-art.is-narrow .okp-lead-scrim {
            background-image: linear-gradient(180deg, rgba(0, 0, 0, 0.10) 0%, rgba(0, 0, 0, 0.42) 40%, rgba(0, 0, 0, 0.80) 72%, rgba(0, 0, 0, 0.90) 100%);
        }
        .okp-lead-row { padding: 28px 32px 28px 32px; }
        .okp-lead.is-narrow .okp-lead-row { padding: 18px; }
        .okp-lead-cover-art { border-radius: 12px; box-shadow: 0 12px 30px rgba(0, 0, 0, 0.30); }
        .okp-lead-glyph { border-radius: 16px; }
        .is-light .okp-lead-glyph { background: alpha(@okp_light_accent, 0.10); color: alpha(@okp_light_link, 0.80); }
        .is-dark .okp-lead-glyph { background: alpha(@okp_dark_text, 0.08); color: alpha(@okp_dark_text, 0.66); }
        .okp-lead-eyebrow { font-size: 12.5px; font-weight: 650; }
        .is-light .okp-lead-eyebrow { color: @okp_light_text_muted; }
        .is-dark .okp-lead-eyebrow { color: @okp_dark_text_muted; }
        .is-light .okp-lead.is-active .okp-lead-eyebrow { color: @okp_light_success; }
        .is-dark .okp-lead.is-active .okp-lead-eyebrow { color: @okp_dark_success; }
        .okp-lead-title { font-size: 34px; font-weight: 750; letter-spacing: -0.015em; }
        .okp-lead.is-narrow .okp-lead-title { font-size: 24px; }
        .okp-lead-meta { font-size: 13.5px; }
        .okp-lead-state { font-size: 12px; font-weight: 650; font-feature-settings: 'tnum'; }
        .is-light .okp-lead-title { color: @okp_light_text; }
        .is-dark .okp-lead-title { color: @okp_dark_text; }
        .is-light .okp-lead-meta, .is-light .okp-lead-state { color: @okp_light_text_muted; }
        .is-dark .okp-lead-meta, .is-dark .okp-lead-state { color: @okp_dark_text_muted; }
        .okp-lead.has-art .okp-lead-title { color: @okp_dark_text; text-shadow: 0 1px 12px rgba(0, 0, 0, 0.35); }
        .okp-lead.has-art .okp-lead-eyebrow, .okp-lead.has-art .okp-lead-meta { color: alpha(@okp_dark_text, 0.80); }
        .okp-lead.has-art .okp-lead-state { color: alpha(@okp_dark_text, 0.88); }
        .okp-lead.has-art progressbar.okp-lead-progress trough { background: alpha(@okp_dark_text, 0.28); }
        .okp-lead.has-art menubutton.okp-lead-more > button { background: alpha(@okp_dark_text, 0.14); color: @okp_dark_text; }
        .okp-lead.has-art menubutton.okp-lead-more > button:hover { background: alpha(@okp_dark_text, 0.24); }
        /* Keep the action row inside the portrait canvas, including the overflow button. */
        .okp-lead.is-narrow progressbar.okp-lead-progress trough { min-width: 96px; }
        progressbar.okp-lead-progress trough {
            min-width: 132px; min-height: 3px; border: none; border-radius: 999px; box-shadow: none;
        }
        progressbar.okp-lead-progress progress {
            min-height: 3px; min-width: 0; margin: 0; border: none; border-radius: 999px; box-shadow: none;
        }
        .is-light progressbar.okp-lead-progress trough { background: alpha(@okp_light_text, 0.16); }
        .is-dark progressbar.okp-lead-progress trough { background: alpha(@okp_dark_text, 0.22); }
        .is-light progressbar.okp-lead-progress progress { background: @okp_stage_accent; }
        .is-dark progressbar.okp-lead-progress progress { background: @okp_dark_accent; }
        .okp-lead-actions { margin-top: 12px; }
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
        .is-light menubutton.okp-lead-more > button { background: alpha(@okp_light_text, 0.08); color: @okp_light_text; }
        .is-dark menubutton.okp-lead-more > button { background: alpha(@okp_dark_text, 0.12); color: @okp_dark_text; }
        .is-light menubutton.okp-lead-more > button:hover { background: alpha(@okp_light_text, 0.14); }
        .is-dark menubutton.okp-lead-more > button:hover { background: alpha(@okp_dark_text, 0.19); }
        .okp-lead-detail-title { font-size: 13px; font-weight: 650; padding: 4px 10px 0 10px; }
        .okp-lead-detail-path { font-size: 12px; padding: 0 10px 6px 10px; opacity: 0.72; }

        /* Under the lead: what can be continued, with its picture; then compact rows, so
           an item without a picture costs a glyph. Both start on the lead's left edge. */
        .okp-home-section { margin: 24px -6px 0 -6px; }
        .okp-home-section-title { font-size: 15px; font-weight: 700; padding-left: 6px; }
        .is-light .okp-home-section-title { color: @okp_light_text; }
        .is-dark .okp-home-section-title { color: @okp_dark_text; }
        button.okp-home-section-link {
            min-height: 26px; padding: 0 10px; border: none; border-radius: 8px;
            background: transparent; box-shadow: none; font-size: 12.5px; font-weight: 600;
        }
        .is-light button.okp-home-section-link { color: @okp_light_link; }
        .is-dark button.okp-home-section-link { color: @okp_dark_accent_fg; }
        .is-light button.okp-home-section-link:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-home-section-link:hover { background: alpha(@okp_dark_text, 0.08); }
        flowbox.okp-recent-tiles, flowbox.okp-recent-tiles > flowboxchild,
        flowbox.okp-continue-cards, flowbox.okp-continue-cards > flowboxchild,
        flowbox.okp-start-libraries, flowbox.okp-start-libraries > flowboxchild,
        flowbox.okp-start-keys, flowbox.okp-start-keys > flowboxchild,
        flowbox.okp-history-rows, flowbox.okp-history-rows > flowboxchild,
        flowbox.okp-palette-swatches, flowbox.okp-palette-swatches > flowboxchild {
            background: transparent; padding: 0; border: none; outline: none;
        }
        button.okp-continue-card {
            min-height: 0; padding: 6px; border: none; border-radius: 14px;
            background: transparent; box-shadow: none; transition: background-color 140ms ease;
        }
        .is-light button.okp-continue-card:hover { background: alpha(@okp_light_text, 0.05); }
        .is-dark button.okp-continue-card:hover { background: alpha(@okp_dark_text, 0.07); }
        .is-light button.okp-continue-card:focus-visible { outline: none; box-shadow: inset 0 0 0 2px alpha(@okp_light_focus, 0.70); }
        .is-dark button.okp-continue-card:focus-visible { outline: none; box-shadow: inset 0 0 0 2px alpha(@okp_dark_focus, 0.80); }
        .okp-continue-card-picture { border-radius: 10px; }
        .okp-continue-card-title { font-size: 13.5px; font-weight: 600; margin-top: 8px; }
        .okp-continue-card-meta { font-size: 12px; margin-top: 2px; font-feature-settings: 'tnum'; }
        .is-light .okp-continue-card-title { color: @okp_light_text; }
        .is-dark .okp-continue-card-title { color: @okp_dark_text; }
        .is-light .okp-continue-card-meta { color: @okp_light_text_muted; }
        .is-dark .okp-continue-card-meta { color: @okp_dark_text_muted; }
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
        .okp-media-thumb.has-art { background: @okp_dark_canvas; }
        /* The glyph is what an item without a picture shows: never through a dimmed one. */
        .okp-media-thumb.has-art .okp-media-thumb-glyph { opacity: 0; }
        .is-light .okp-media-thumb-glyph { color: alpha(@okp_light_link, 0.78); }
        .is-dark .okp-media-thumb-glyph { color: alpha(@okp_dark_text, 0.62); }
        .is-light .okp-media-thumb.is-missing { background: alpha(@okp_light_warning, 0.12); }
        .is-dark .okp-media-thumb.is-missing { background: alpha(@okp_dark_warning, 0.12); }
        .is-light .okp-media-thumb.is-missing .okp-media-thumb-glyph { color: @okp_light_warning; }
        .is-dark .okp-media-thumb.is-missing .okp-media-thumb-glyph { color: @okp_dark_warning; }
        .okp-media-thumb.is-finished picture { opacity: 0.62; }
        /* A song: its square cover on a wash of its own colours, never between black bars. */
        picture.okp-media-thumb-wash { filter: blur(14px) saturate(1.25); opacity: 0.85; }
        picture.okp-media-thumb-cover { box-shadow: 0 2px 8px rgba(0, 0, 0, 0.30); }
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

        /* ---- First run: one place to open something, from the page's top-left -------- */
        .okp-start-band { padding: 30px 32px 28px 32px; border-radius: 16px; }
        .okp-home-page.is-narrow .okp-start-band { padding: 22px 20px 20px 20px; }
        .okp-start-band.is-secondary { margin-top: 16px; padding: 22px 24px 20px 24px; }
        /* Connected and nothing played yet: opening is one row above the library's films. */
        .okp-home-page .okp-start-band.is-compact { padding: 0; border: none; background: transparent; margin: 18px 0 6px 0; }
        .okp-home-page .okp-start-band.is-compact .okp-start-buttons { margin-top: 0; }
        .okp-start-strip-hint { font-size: 12.5px; margin-left: 4px; }
        .is-light .okp-start-strip-hint { color: @okp_light_text_muted; }
        .is-dark .okp-start-strip-hint { color: @okp_dark_text_muted; }
        .okp-home-jellyfin-lead { margin-bottom: 4px; }
        .is-light .okp-start-band { background: @okp_light_surface; border: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-start-band { background: alpha(@okp_dark_text, 0.045); border: 1px solid alpha(@okp_dark_text, 0.09); }
        .okp-start-mark { margin-bottom: 16px; }
        .okp-start-title { font-size: 26px; font-weight: 750; letter-spacing: -0.01em; }
        .okp-start-band.is-secondary .okp-start-title { font-size: 18px; }
        .okp-start-copy { font-size: 14px; margin-top: 4px; }
        .is-light .okp-start-title { color: @okp_light_text; }
        .is-dark .okp-start-title { color: @okp_dark_text; }
        .is-light .okp-start-copy { color: @okp_light_text_muted; }
        .is-dark .okp-start-copy { color: @okp_dark_text_muted; }
        .okp-start-buttons { margin-top: 20px; }
        button.okp-start-primary, button.okp-start-secondary {
            min-height: 38px; padding: 0 18px 0 14px; border: none; border-radius: 999px; box-shadow: none;
            font-size: 13.5px; font-weight: 650; transition: background-color 140ms ease;
        }
        .is-light button.okp-start-primary { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-dark button.okp-start-primary { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-light button.okp-start-primary:hover { background: @okp_light_accent_hover; }
        .is-dark button.okp-start-primary:hover { background: @okp_dark_accent_hover; }
        /* One filled button on the page: the second way in is a quiet tonal one. */
        .is-light button.okp-start-secondary { background: alpha(@okp_light_text, 0.07); color: @okp_light_text; }
        .is-dark button.okp-start-secondary { background: alpha(@okp_dark_text, 0.10); color: @okp_dark_text; }
        .is-light button.okp-start-secondary:hover { background: alpha(@okp_light_text, 0.12); }
        .is-dark button.okp-start-secondary:hover { background: alpha(@okp_dark_text, 0.16); }
        .is-light button.okp-start-primary:focus-visible, .is-light button.okp-start-secondary:focus-visible,
        .is-light button.okp-start-library:focus-visible { outline: none; box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.70); }
        .is-dark button.okp-start-primary:focus-visible, .is-dark button.okp-start-secondary:focus-visible,
        .is-dark button.okp-start-library:focus-visible { outline: none; box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.80); }
        .okp-start-key {
            min-width: 10px; padding: 1px 7px; border-radius: 6px; font-size: 11.5px; font-weight: 650;
        }
        .is-light .okp-start-key { background: @okp_light_canvas; border: 1px solid @okp_light_border_subtle; color: @okp_light_text; }
        .is-dark .okp-start-key { background: alpha(@okp_dark_text, 0.06); border: 1px solid alpha(@okp_dark_text, 0.14); color: @okp_dark_text; }
        .okp-start-key-action { font-size: 12px; }
        .is-light .okp-start-key-action { color: @okp_light_text_muted; }
        .is-dark .okp-start-key-action { color: @okp_dark_text_muted; }
        button.okp-start-library {
            padding: 10px 12px; border-radius: 14px; box-shadow: none;
            transition: background-color 140ms ease, border-color 140ms ease;
        }
        .is-light button.okp-start-library { background: @okp_light_surface; border: 1px solid @okp_light_border_subtle; }
        .is-dark button.okp-start-library { background: alpha(@okp_dark_text, 0.045); border: 1px solid alpha(@okp_dark_text, 0.09); }
        .is-light button.okp-start-library:hover { background: alpha(@okp_light_accent, 0.06); border-color: alpha(@okp_light_accent, 0.42); }
        .is-dark button.okp-start-library:hover { background: alpha(@okp_dark_text, 0.09); border-color: alpha(@okp_dark_text, 0.22); }
        .okp-start-library-icon { border-radius: 10px; }
        .is-light .okp-start-library-icon { background: alpha(@okp_light_accent, 0.12); color: @okp_light_link; }
        .is-dark .okp-start-library-icon { background: alpha(@okp_dark_text, 0.09); color: alpha(@okp_dark_text, 0.82); }
        .okp-start-library-title { font-size: 14px; font-weight: 650; }
        .okp-start-library-detail { font-size: 12.5px; }
        .is-light .okp-start-library-title { color: @okp_light_text; }
        .is-dark .okp-start-library-title { color: @okp_dark_text; }
        .is-light .okp-start-library-detail, .is-light .okp-start-library-chevron { color: @okp_light_text_muted; }
        .is-dark .okp-start-library-detail, .is-dark .okp-start-library-chevron { color: @okp_dark_text_muted; }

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
            background: transparent; color: @okp_dark_accent_fg; box-shadow: inset 0 0 0 1px alpha(@okp_dark_accent, 0.42);
        }
        .is-light button.okp-studio-sidebar-row.okp-studio-sidebar-open.is-secondary:hover { background: alpha(@okp_light_accent, 0.08); }
        .is-dark button.okp-studio-sidebar-row.okp-studio-sidebar-open.is-secondary:hover { background: alpha(@okp_dark_accent, 0.12); }
        .okp-studio-sidebar-section { padding-top: 16px; }
        menubutton.okp-browse-menu-button > button { min-height: 30px; padding: 0 10px 0 10px; border-radius: 999px; }
        .is-light menubutton.okp-browse-menu-button > button { background: alpha(@okp_light_accent, 0.12); color: @okp_light_link; }
        .is-dark menubutton.okp-browse-menu-button > button { background: alpha(@okp_dark_accent, 0.16); color: @okp_dark_accent_fg; }
        .is-light menubutton.okp-browse-menu-button > button:hover { background: alpha(@okp_light_accent, 0.20); }
        .is-dark menubutton.okp-browse-menu-button > button:hover { background: alpha(@okp_dark_accent, 0.26); }

        /* ---- History ---------------------------------------------------------------- */
        .okp-history-page { padding: 50px 26px 32px; }
        /* One toolbar: what to show, then how to find and view it. */
        .okp-history-toolbar { margin: 10px 0 12px 0; }
        .okp-view-tabs { margin: 0 2px 0 10px; }
        button.okp-view-tab {
            min-height: 30px; min-width: 0; padding: 2px 0 0 0; margin: 0;
            border: none; border-bottom: 2px solid transparent; border-radius: 0;
            background: transparent; box-shadow: none; font-size: 13px; font-weight: 500;
            transition: color 120ms ease, border-color 120ms ease;
        }
        .is-light button.okp-view-tab { color: @okp_light_text_muted; }
        .is-dark button.okp-view-tab { color: @okp_dark_text_muted; }
        .is-light button.okp-view-tab:hover { color: @okp_light_text; }
        .is-dark button.okp-view-tab:hover { color: @okp_dark_text; }
        .is-light button.okp-view-tab.is-selected { color: @okp_light_text; font-weight: 600; border-bottom-color: @okp_light_accent; }
        .is-dark button.okp-view-tab.is-selected { color: @okp_dark_text; font-weight: 600; border-bottom-color: @okp_dark_accent; }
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
        .is-dark .okp-now-eyebrow, .is-dark .okp-now-next-heading { color: @okp_dark_accent_fg; }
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
        .okp-topbar.is-tight { padding: 0 4px; }
        .okp-topbar.is-tight menubutton.okp-topbar-fold > button { padding: 0 3px; }
        .okp-topbar.is-tight button.okp-topbar-private.is-glyph { min-width: 16px; }
        .okp-topbar.is-tight button.okp-player-window-control { min-width: 26px; margin: 0; }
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
            color: @okp_dark_accent_fg;
        }
        .is-light button.okp-topbar-private:hover { background: alpha(@okp_light_accent, 0.18); }
        .is-dark button.okp-topbar-private:hover { background: alpha(@okp_dark_accent, 0.26); }
        /* Only its glyph, where the word has no room: a round button of the same height. */
        button.okp-topbar-private.is-glyph { min-width: 26px; padding: 0 5px; }

        button.okp-topbar-feedback {
            min-height: 28px;
            padding: 0 11px;
            border: 1px solid transparent;
            border-radius: 999px;
            box-shadow: none;
            font-size: 12.5px;
            font-weight: 700;
            transition: background-color 120ms ease, border-color 120ms ease;
        }
        .is-light button.okp-topbar-feedback {
            background: alpha(@okp_light_accent, 0.13);
            border-color: alpha(@okp_light_accent, 0.28);
            color: @okp_light_link;
        }
        .is-dark button.okp-topbar-feedback {
            background: alpha(@okp_dark_accent, 0.20);
            border-color: alpha(@okp_dark_accent, 0.36);
            color: @okp_dark_accent_fg;
        }
        .is-light button.okp-topbar-feedback:hover {
            background: alpha(@okp_light_accent, 0.22);
            border-color: alpha(@okp_light_accent, 0.45);
        }
        .is-dark button.okp-topbar-feedback:hover {
            background: alpha(@okp_dark_accent, 0.30);
            border-color: alpha(@okp_dark_accent, 0.55);
        }
        button.okp-topbar-feedback.is-glyph { min-width: 28px; padding: 0 6px; }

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
        .okp-now-chip-sleeve { border-radius: 6px; }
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

        .okp-cmdk-results {
            padding: 6px;
            border-radius: 12px;
            border: 1px solid transparent;
            box-shadow: 0 14px 36px rgba(0, 0, 0, 0.24);
        }
        .is-light .okp-cmdk-results {
            background: @okp_light_surface;
            border-color: @okp_light_border_subtle;
        }
        .is-dark .okp-cmdk-results {
            background: @okp_dark_surface_raised;
            border-color: @okp_dark_border_subtle;
        }
        button.okp-cmdk-row {
            min-height: 44px;
            padding: 6px 10px;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
        }
        .is-light button.okp-cmdk-row:hover,
        .is-light button.okp-cmdk-row.is-selected { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-cmdk-row:hover,
        .is-dark button.okp-cmdk-row.is-selected { background: alpha(@okp_dark_text, 0.09); }
        /* Every result starts with the same square, so every title starts at one x. */
        .okp-cmdk-row-icon, .okp-cmdk-row-thumb, .okp-cmdk-row-cover { border-radius: 7px; }
        .is-light .okp-cmdk-row-icon { background: alpha(@okp_light_text, 0.06); color: @okp_light_text_muted; }
        .is-dark .okp-cmdk-row-icon { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_text_muted; }
        .okp-cmdk-group { font-size: 11px; font-weight: 650; padding: 8px 10px 3px 10px; }
        .is-light .okp-cmdk-group { color: @okp_light_text_muted; }
        .is-dark .okp-cmdk-group { color: @okp_dark_text_muted; }
        .okp-cmdk-row-title { font-size: 13px; font-weight: 600; }
        .okp-cmdk-row-detail { font-size: 11.5px; }
        .okp-cmdk-row-hint { font-size: 11px; font-weight: 500; }
        .is-light .okp-cmdk-row-title { color: @okp_light_text; }
        .is-dark .okp-cmdk-row-title { color: @okp_dark_text; }
        .is-light .okp-cmdk-row-detail,
        .is-light .okp-cmdk-row-hint { color: @okp_light_text_muted; }
        .is-dark .okp-cmdk-row-detail,
        .is-dark .okp-cmdk-row-hint { color: @okp_dark_text_muted; }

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

        /* Check buttons take the palette's accent, never the toolkit's own blue. */
        checkbutton > check { min-width: 16px; min-height: 16px; margin-right: 8px; border-radius: 5px; box-shadow: none; -gtk-icon-source: none; transition: background-color 120ms ease, border-color 120ms ease; }
        .is-light checkbutton > check { background: @okp_light_surface_raised; border: 1px solid @okp_light_border; }
        .is-dark checkbutton > check { background: @okp_dark_surface_raised; border: 1px solid @okp_dark_border; }
        .is-light checkbutton:hover > check { border-color: @okp_light_focus; }
        .is-dark checkbutton:hover > check { border-color: @okp_dark_focus; }
        .is-light checkbutton > check:checked { background: @okp_light_accent; border-color: @okp_light_accent; color: @okp_light_on_accent; -gtk-icon-source: -gtk-icontheme('okp-object-select-symbolic'); }
        .is-dark checkbutton > check:checked { background: @okp_dark_accent; border-color: @okp_dark_accent; color: @okp_dark_on_accent; -gtk-icon-source: -gtk-icontheme('okp-object-select-symbolic'); }
        .is-light checkbutton:focus-visible > check { outline: 2px solid alpha(@okp_light_focus, 0.85); outline-offset: 2px; }
        .is-dark checkbutton:focus-visible > check { outline: 2px solid alpha(@okp_dark_focus, 0.85); outline-offset: 2px; }
        .is-light checkbutton { color: @okp_light_text; }
        .is-dark checkbutton { color: @okp_dark_text; }

        /* Playback failed: one calm card over the canvas. Retry is the only accent; the
           technical reason folds away with a copy button. */
        .okp-error-card { padding: 32px; border-radius: 16px; }
        .okp-root.is-light .okp-error-card { background: @okp_light_surface; border: 1px solid @okp_light_border_subtle; box-shadow: 0 20px 52px rgba(0, 0, 0, 0.22); color: @okp_light_text; }
        .okp-root.is-dark .okp-error-card { background: @okp_stage_surface; border: 1px solid @okp_stage_border; box-shadow: 0 20px 52px rgba(0, 0, 0, 0.50); color: @okp_dark_text; }
        .okp-error-icon { margin-bottom: 4px; }
        .okp-root.is-light .okp-error-icon { color: @okp_light_danger; }
        .okp-root.is-dark .okp-error-icon { color: @okp_dark_danger; }
        .okp-error-title { font-size: 18px; font-weight: 650; }
        .okp-error-body { font-size: 13px; margin-bottom: 10px; }
        .okp-root.is-light .okp-error-body { color: @okp_light_text_muted; }
        .okp-root.is-dark .okp-error-body { color: alpha(@okp_dark_text, 0.70); }
        button.okp-error-primary, button.okp-error-secondary {
            min-height: 34px; padding: 0 18px; border: none; border-radius: 9px; box-shadow: none;
            font-size: 13px; font-weight: 650; transition: background-color 140ms ease;
        }
        .okp-root.is-light button.okp-error-primary { background: @okp_light_accent; color: @okp_light_on_accent; }
        .okp-root.is-dark button.okp-error-primary { background: @okp_stage_accent; color: @okp_stage_on_accent; }
        .okp-root.is-light button.okp-error-primary:hover { background: @okp_light_accent_hover; }
        .okp-root.is-dark button.okp-error-primary:hover { background: shade(@okp_stage_accent, 1.12); }
        .okp-root.is-light button.okp-error-primary:disabled { background: alpha(@okp_light_text, 0.08); color: alpha(@okp_light_text, 0.40); }
        .okp-root.is-dark button.okp-error-primary:disabled { background: alpha(@okp_dark_text, 0.08); color: alpha(@okp_dark_text, 0.40); }
        .okp-root.is-light button.okp-error-secondary { background: alpha(@okp_light_text, 0.07); color: @okp_light_text; }
        .okp-root.is-dark button.okp-error-secondary { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_text; }
        .okp-root.is-light button.okp-error-secondary:hover { background: alpha(@okp_light_text, 0.12); }
        .okp-root.is-dark button.okp-error-secondary:hover { background: alpha(@okp_dark_text, 0.14); }
        .okp-root.is-light button.okp-error-primary:focus-visible, .okp-root.is-light button.okp-error-secondary:focus-visible { outline: 2px solid alpha(@okp_light_focus, 0.85); outline-offset: 2px; }
        .okp-root.is-dark button.okp-error-primary:focus-visible, .okp-root.is-dark button.okp-error-secondary:focus-visible { outline: 2px solid alpha(@okp_stage_accent_fg, 0.85); outline-offset: 2px; }
        expander.okp-error-expander { margin-top: 10px; font-size: 12.5px; }
        .okp-root.is-light expander.okp-error-expander title { color: @okp_light_text_muted; }
        .okp-root.is-dark expander.okp-error-expander title { color: alpha(@okp_dark_text, 0.70); }
        .okp-error-details-box { margin-top: 8px; padding: 10px 8px 10px 12px; border-radius: 8px; }
        .okp-root.is-light .okp-error-details-box { background: @okp_light_canvas; border: 1px solid @okp_light_border_subtle; }
        .okp-root.is-dark .okp-error-details-box { background: shade(@okp_stage_surface, 0.78); border: 1px solid @okp_stage_border; }
        .okp-error-details { font-family: monospace; font-size: 11.5px; }
        .okp-root.is-light .okp-error-details { color: @okp_light_text_muted; }
        .okp-root.is-dark .okp-error-details { color: alpha(@okp_dark_text, 0.70); }
        button.okp-error-copy { min-width: 28px; min-height: 28px; padding: 0; border-radius: 7px; background: transparent; box-shadow: none; }
        .okp-root.is-light button.okp-error-copy { color: @okp_light_link; }
        .okp-root.is-dark button.okp-error-copy { color: @okp_stage_accent_fg; }
        .okp-root.is-light button.okp-error-copy:hover { background: alpha(@okp_light_text, 0.07); }
        .okp-root.is-dark button.okp-error-copy:hover { background: alpha(@okp_dark_text, 0.09); }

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

        /* YouTube shares the browse canvas, type scale and focus colour. */
        .yt-header { padding: 12px 18px 5px; }
        .yt-filters { padding: 4px 18px 11px; border-bottom: 1px solid transparent; }
        .yt-feed { padding: 12px 18px 18px; }
        .yt-rail { border-right: 1px solid transparent; }
        .yt-rail-body { padding: 4px 10px 16px; }
        .yt-heading { margin: 13px 8px 5px; font-size: 12px; font-weight: 650; }
        .yt-hint { margin: 5px 8px; font-size: 12px; }
        .yt-count { font-size: 11.5px; font-feature-settings: 'tnum'; }
        .yt-name { font-size: 13px; }
        .yt-title { font-size: 14px; font-weight: 650; }
        .yt-header .yt-title { margin-right: 8px; font-size: 16px; }
        .yt-note { font-size: 12px; }
        .yt-byline { font-size: 12px; font-weight: 600; }
        .yt-why { padding: 2px 7px; font-size: 11px; font-weight: 600; border-radius: 10px; }
        .yt-thumb { border-radius: 8px; }
        .yt-thumb progressbar trough, .yt-thumb progressbar progress { min-width: 0; margin: 0; min-height: 4px; border: none; border-radius: 0; }
        .yt-badge { margin: 6px; padding: 2px 5px; border-radius: 5px; font-size: 11px; font-weight: 650; }
        .yt-card { padding: 10px; border: 1px solid transparent; border-radius: 12px; transition: border-color 100ms ease; }
        .yt-actions { margin-top: 3px; }
        .yt-shelf { padding: 12px 18px 4px; }
        .yt-shelf-strip { padding-bottom: 8px; }
        .yt-offer { transition: border-color 100ms ease, opacity 140ms ease; }
        .yt-offer.is-away { opacity: 0; }
        .yt-pop { padding: 5px; }
        .yt-empty { padding: 60px 12px; }
        .yt-banner { padding: 7px 12px; margin: 8px 18px 0; border-radius: 9px; }
        .yt-footer { padding: 9px 18px; font-size: 11px; border-top: 1px solid transparent; }
        entry.yt-search { padding: 0 10px; min-height: 32px; min-width: 0; border: 1px solid transparent; box-shadow: none; border-radius: 9px; font-size: 13px; }
        button.yt-button, menubutton.yt-menu > button {
            padding: 0 8px; min-height: 29px; min-width: 12px; margin: 0;
            border-radius: 7px; box-shadow: none; border: 1px solid transparent;
            background: transparent; font-weight: 500; font-size: 12px;
        }
        button.yt-button.yt-nav { min-height: 32px; }
        button.yt-button.yt-channel { min-height: 0; padding: 0; border: none; }
        button.yt-button.yt-tab { border-radius: 0; border-bottom: 2px solid transparent; padding: 0 3px; }
        button.yt-button.yt-refresh { font-size: 18px; padding: 0 5px; }
        button.yt-button.yt-choice { border-radius: 16px; padding: 0 10px; min-height: 26px; }
        .yt-actions button.yt-button, .yt-actions menubutton.yt-menu > button { min-height: 25px; min-width: 12px; padding: 0 7px; font-size: 11.5px; }
        .yt-actions button.yt-button.yt-apart { margin-left: 14px; }
        .yt-button.is-selected, .yt-nav.is-selected .yt-name { font-weight: 650; }
        .yt-page .yt-button:disabled { opacity: 0.48; }
        .is-light .yt-page { background: @okp_light_canvas; color: @okp_light_text; }
        .is-light .yt-rail, .is-light .yt-card, .is-light entry.yt-search { background: @okp_light_surface; border-color: @okp_light_border_subtle; color: @okp_light_text; }
        .is-light .yt-filters { border-color: @okp_light_border_subtle; }
        .is-light .yt-footer { border-color: @okp_light_border_subtle; color: @okp_light_text_muted; }
        .is-light .yt-heading, .is-light .yt-note, .is-light .yt-hint, .is-light .yt-count { color: @okp_light_text_muted; }
        .is-light .yt-why, .is-light .yt-banner, .is-light .yt-thumb { color: @okp_light_accent; background: alpha(@okp_light_accent, 0.09); }
        .is-light .yt-thumb progressbar progress { background: @okp_light_accent; }
        .is-light .yt-thumb progressbar trough { background: @okp_light_border; }
        .is-light .yt-badge { background: alpha(@okp_light_text, 0.92); color: @okp_light_canvas; }
        .is-light .yt-card:hover { border-color: alpha(@okp_light_accent, 0.45); }
        .is-light .yt-card.is-selected, .is-light entry.yt-search:focus-within { border-color: @okp_light_accent; box-shadow: 0 0 0 1px @okp_light_accent; }
        .is-light button.yt-button, .is-light menubutton.yt-menu > button { color: @okp_light_text; }
        .is-light .yt-actions button.yt-button, .is-light .yt-actions menubutton.yt-menu > button, .is-light .yt-filters button.yt-button, .is-light .yt-filters menubutton.yt-menu > button { border-color: @okp_light_border_subtle; background: alpha(@okp_light_text, 0.025); }
        .is-light button.yt-button.yt-global, .is-light button.yt-button.yt-channel:hover { color: @okp_light_accent; }
        .is-light button.yt-button:hover, .is-light menubutton.yt-menu > button:hover { background: alpha(@okp_light_accent, 0.13); color: @okp_light_accent; }
        .is-light button.yt-button.is-selected, .is-light menubutton.yt-menu.is-selected > button { background: alpha(@okp_light_accent, 0.11); color: @okp_light_accent; }
        .is-light button.yt-button.yt-choice.is-selected { border-color: alpha(@okp_light_accent, 0.65); }
        .is-light button.yt-button.yt-tab.is-selected { background: transparent; color: @okp_light_text; border-bottom-color: @okp_light_accent; }
        .is-light .yt-actions button.yt-button.yt-play { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light .yt-actions button.yt-button.yt-play:hover { background: @okp_light_accent_hover; }
        .is-dark .yt-page { background: @okp_dark_canvas; color: @okp_dark_text; }
        .is-dark .yt-rail, .is-dark .yt-card, .is-dark entry.yt-search { background: @okp_dark_surface_raised; border-color: @okp_dark_border_subtle; color: @okp_dark_text; }
        .is-dark .yt-filters { border-color: @okp_dark_border_subtle; }
        .is-dark .yt-footer { border-color: @okp_dark_border_subtle; color: @okp_dark_text_muted; }
        .is-dark .yt-heading, .is-dark .yt-note, .is-dark .yt-hint, .is-dark .yt-count { color: @okp_dark_text_muted; }
        .is-dark .yt-why, .is-dark .yt-banner, .is-dark .yt-thumb { color: @okp_dark_accent_fg; background: alpha(@okp_dark_accent, 0.09); }
        .is-dark .yt-thumb progressbar progress { background: @okp_dark_accent; }
        .is-dark .yt-thumb progressbar trough { background: @okp_dark_border; }
        .is-dark .yt-badge { background: alpha(@okp_dark_text, 0.92); color: @okp_dark_canvas; }
        .is-dark .yt-card:hover { border-color: alpha(@okp_dark_accent, 0.45); }
        .is-dark .yt-card.is-selected, .is-dark entry.yt-search:focus-within { border-color: @okp_dark_accent; box-shadow: 0 0 0 1px @okp_dark_accent; }
        .is-dark button.yt-button, .is-dark menubutton.yt-menu > button { color: @okp_dark_text; }
        .is-dark .yt-actions button.yt-button, .is-dark .yt-actions menubutton.yt-menu > button, .is-dark .yt-filters button.yt-button, .is-dark .yt-filters menubutton.yt-menu > button { border-color: @okp_dark_border_subtle; background: alpha(@okp_dark_text, 0.025); }
        .is-dark button.yt-button.yt-global, .is-dark button.yt-button.yt-channel:hover { color: @okp_dark_accent_fg; }
        .is-dark button.yt-button:hover, .is-dark menubutton.yt-menu > button:hover { background: alpha(@okp_dark_accent, 0.13); color: @okp_dark_accent_fg; }
        .is-dark button.yt-button.is-selected, .is-dark menubutton.yt-menu.is-selected > button { background: alpha(@okp_dark_accent, 0.11); color: @okp_dark_accent_fg; }
        .is-dark button.yt-button.yt-choice.is-selected { border-color: alpha(@okp_dark_accent, 0.65); }
        .is-dark button.yt-button.yt-tab.is-selected { background: transparent; color: @okp_dark_text; border-bottom-color: @okp_dark_accent; }
        .is-dark .yt-actions button.yt-button.yt-play { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark .yt-actions button.yt-button.yt-play:hover { background: @okp_dark_accent_hover; }

        /* Video top-bar X-Ray and Feedback pills + X-Ray side drawer. */
        button.okp-player-xray-button, button.okp-player-feedback-button {
            min-height: 28px;
            padding: 0 11px;
            border-radius: 999px;
            border: 1px solid rgba(255, 255, 255, 0.24);
            background: rgba(16, 20, 28, 0.62);
            color: #f4f7fb;
            font-size: 12px;
            font-weight: 700;
            box-shadow: none;
            transition: background-color 120ms ease, border-color 120ms ease;
        }
        button.okp-player-xray-button:hover, button.okp-player-feedback-button:hover {
            background: rgba(34, 44, 62, 0.85);
            border-color: rgba(255, 255, 255, 0.45);
        }
        .okp-scribe-dot { min-width: 9px; min-height: 9px; border-radius: 999px; background: #3cba6e; }
        .okp-scribe-dot.is-failed { background: #e5605e; }
        .okp-scribe-menu { padding: 12px 8px 8px; }
        .okp-scribe-menu-title { margin: 0 9px; font-size: 14px; font-weight: 700; color: #ffffff; }
        .okp-scribe-menu-detail { margin: 0 9px; font-size: 12.5px; color: rgba(235, 240, 248, 0.72); }
        .okp-scribe-menu separator { margin: 8px 9px 4px; background: rgba(255, 255, 255, 0.14); }
        button.okp-scribe-menu-row { padding: 7px 9px; border-radius: 7px; border: none; box-shadow: none; background: transparent; color: #eef2f7; font-size: 13px; }
        button.okp-scribe-menu-row:hover, button.okp-scribe-menu-row:focus-visible { background: alpha(@okp_dark_accent, 0.24); }
        .okp-xray-panel {
            padding: 14px;
            border-radius: 14px;
            background: rgba(14, 18, 25, 0.90);
            border: 1px solid rgba(255, 255, 255, 0.14);
            color: #eef2f7;
            box-shadow: 0 12px 34px rgba(0, 0, 0, 0.48);
        }
        .okp-xray-badge {
            padding: 2px 7px;
            border-radius: 5px;
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
            font-size: 10px;
            font-weight: 800;
            letter-spacing: 0.08em;
        }
        .okp-xray-title { font-size: 14px; font-weight: 700; color: #ffffff; }
        .okp-xray-section { font-size: 10.5px; font-weight: 700; letter-spacing: 0.08em; color: rgba(235, 240, 248, 0.58); margin-top: 4px; }
        .okp-xray-status { font-size: 12.5px; color: rgba(235, 240, 248, 0.72); }
        button.okp-xray-actor-row, button.okp-xray-chapter-row {
            padding: 6px 8px;
            border-radius: 8px;
            background: rgba(255, 255, 255, 0.05);
            border: none;
            box-shadow: none;
            color: #eef2f7;
        }
        button.okp-xray-actor-row:hover, button.okp-xray-chapter-row:hover {
            background: rgba(255, 255, 255, 0.12);
        }
        .okp-xray-avatar { border-radius: 8px; background: rgba(255, 255, 255, 0.08); }
        .okp-xray-actor-name { font-size: 13px; font-weight: 600; color: #ffffff; }
        .okp-xray-actor-role { font-size: 11.5px; color: rgba(235, 240, 248, 0.65); }
        .okp-xray-credits { padding: 4px 8px 6px 50px; }
        .okp-xray-credit-item { font-size: 12px; color: rgba(235, 240, 248, 0.88); }
";

#[cfg(test)]
mod tests {
    #[test]
    fn shell_rules_have_unique_selectors() {
        let mut css = super::SHELL_CSS.to_owned();
        while let Some(start) = css.find("/*") {
            let end = start + css[start..].find("*/").expect("unterminated CSS comment") + 2;
            css.replace_range(start..end, " ");
        }
        let mut selectors = std::collections::HashSet::new();
        for rule in css.split('}').filter_map(|r| r.split_once('{')) {
            for part in rule.0.split(',') {
                let selector = part.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(
                    selectors.insert(selector.clone()),
                    "duplicate selector {selector}"
                );
            }
        }
        assert!(!selectors.is_empty());
    }
}

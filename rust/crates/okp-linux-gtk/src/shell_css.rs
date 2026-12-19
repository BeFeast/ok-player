//! Rules for the start surfaces, Now Playing, the empty History and the drawer, loaded after
//! the rest of the stylesheet so they settle the earlier, more general rules.

pub(crate) const SHELL_CSS: &str = "
        /* Start page: an empty Home. */
        .okp-start-page { padding: 48px 56px 56px 56px; }
        .okp-start-intro { margin-bottom: 30px; }
        .okp-start-intro .okp-welcome-brand-tile { margin-bottom: 0; }
        label.okp-first-run-title.okp-start-title {
            font-size: 30px; font-weight: 750; letter-spacing: -0.02em; margin: 0 0 2px 0;
        }
        label.okp-first-run-copy.okp-start-copy { font-size: 15px; margin: 0; }

        /* The four ways in, as tiles. */
        flowbox.okp-start-tiles, flowbox.okp-start-tiles > flowboxchild {
            background: transparent; padding: 0; outline: none;
        }
        flowbox.okp-start-tiles > flowboxchild { min-width: 220px; }
        flowbox.okp-start-tiles.is-compact > flowboxchild { min-width: 200px; }
        button.okp-start-tile {
            min-height: 120px; padding: 20px 20px 18px 20px; border-radius: 14px;
            border: 1px solid transparent; box-shadow: none;
            transition: background-color 140ms ease, border-color 140ms ease;
        }
        flowbox.okp-start-tiles.is-compact button.okp-start-tile {
            min-height: 0; padding: 11px 14px; border-radius: 12px;
        }
        .okp-start-tile-icon { border-radius: 12px; }
        .okp-start-tiles.is-compact .okp-start-tile-icon { border-radius: 10px; }
        .okp-start-tile-title { font-size: 15.5px; font-weight: 700; }
        .okp-start-tiles.is-compact .okp-start-tile-title { font-size: 14px; }
        .okp-start-tile-detail { font-size: 12.5px; }
        .okp-start-tiles.is-compact .okp-start-tile-detail { font-size: 12px; }

        .is-light button.okp-start-tile {
            background: @okp_light_surface_raised; border-color: @okp_light_border_subtle;
            color: @okp_light_text;
        }
        .is-light button.okp-start-tile:hover {
            background: alpha(@okp_light_accent, 0.06); border-color: alpha(@okp_light_accent, 0.45);
        }
        .is-light button.okp-start-tile:active { background: alpha(@okp_light_accent, 0.12); }
        .is-light button.okp-start-tile:focus-visible { border-color: @okp_light_focus; }
        .is-light .okp-start-tile-icon { background: alpha(@okp_light_accent, 0.12); color: @okp_light_link; }
        .is-light .okp-start-tile.is-file .okp-start-tile-icon { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light .okp-start-tile-title { color: @okp_light_text; }
        .is-light .okp-start-tile-detail { color: @okp_light_text_muted; }

        .is-dark button.okp-start-tile {
            background: alpha(@okp_dark_text, 0.045); border-color: alpha(@okp_dark_text, 0.08);
            color: @okp_dark_text;
        }
        .is-dark button.okp-start-tile:hover {
            background: alpha(@okp_dark_accent, 0.10); border-color: alpha(@okp_dark_accent, 0.42);
        }
        .is-dark button.okp-start-tile:active { background: alpha(@okp_dark_accent, 0.16); }
        .is-dark button.okp-start-tile:focus-visible { border-color: @okp_dark_focus; }
        .is-dark .okp-start-tile-icon { background: alpha(@okp_dark_accent, 0.16); color: @okp_dark_accent; }
        .is-dark .okp-start-tile.is-file .okp-start-tile-icon { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark .okp-start-tile-title { color: @okp_dark_text; }
        .is-dark .okp-start-tile-detail { color: @okp_dark_text_muted; }

        /* Dragging over the window lights up the file tile: that is where a drop goes. */
        .is-light .okp-empty-surface.is-drop-target button.okp-start-tile.is-file {
            background: alpha(@okp_light_accent, 0.14); border-color: @okp_light_accent;
        }
        .is-dark .okp-empty-surface.is-drop-target button.okp-start-tile.is-file {
            background: alpha(@okp_dark_accent, 0.18); border-color: @okp_dark_accent;
        }

        /* Home with history: the compact row between the hero and the shelf. */
        .okp-home-quick-section { padding: 18px 36px 4px 36px; }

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

        /* Chapters and Up Next drawer. */
        .okp-chapter-row .okp-up-next-file { font-size: 13.5px; }
        .okp-up-next-list row.okp-add-files-row { min-height: 40px; margin: 8px 6px; font-weight: 600; }
        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-files-row {
            background: transparent; border-color: @okp_light_border_subtle;
        }
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row {
            background: transparent; border-color: alpha(@okp_dark_text, 0.12);
        }

        /* Settings framed by the desktop: the rail opens with its own heading. */
        .okp-settings-rail-heading { font-size: 17px; font-weight: 700; padding: 2px 6px 12px 6px; }
        window.okp-settings-window.is-dark .okp-settings-rail-heading { color: @okp_dark_text; }
        window.okp-settings-window.is-light .okp-settings-rail-heading { color: @okp_light_text; }
        window.okp-settings-window.is-desktop-framed .okp-settings-rail { padding-top: 16px; }
";

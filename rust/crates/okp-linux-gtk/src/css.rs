use super::*;

/// Corner radius of the rounded OK Player shell, logical px. The stylesheet
/// below states the same number literally (CSS is a static string); the
/// `shell_radius_matches_the_stylesheet` test pins the two together, and the
/// native video plane cuts matching transparent corner arcs (#778).
pub(crate) const SHELL_CORNER_RADIUS_PX: i32 = 14;

pub(crate) const OKP_STYLESHEET: &str = "
        /* Design tokens. Brand colours are not written in this sheet: palette.rs
           generates `@define-color okp_light_<role>` and `okp_dark_<role>` for
           every semantic role of brand/palette.json and `stylesheet()` puts
           them in front of it, so the shell retints from that one shared file.
           Light surfaces use the light roles, dark surfaces the dark roles;
           alpha()/shade() derive every state from them. */

        /* The video plane is not chrome: video gets no palette tint. */
        @define-color okp_bg #050507;

        @define-color okp_light_accent_hover shade(@okp_light_accent, 0.86);
        @define-color okp_dark_accent_hover shade(@okp_dark_accent, 1.12);
        @define-color okp_dark_accent_pressed shade(@okp_dark_accent, 0.86);
        /* A filled destructive control carries a white glyph in either theme,
           so it uses the light scheme's danger, which holds that contrast. */
        @define-color okp_danger_fill @okp_light_danger;

        .okp-root {
            background: @okp_bg;
        }

        .okp-root.okp-native-video.has-active-video-plane,
        window.okp-player-window.okp-native-video.has-active-video-plane,
        .okp-video-plane.okp-native-video {
            background: transparent;
        }

        window.okp-player-window {
            background: @okp_bg;
        }

        /* Keep shadow extents stable across focus changes. GTK excludes the
           shadow from the Wayland window geometry and handles its outer rim. */
        window.okp-framed-window.csd {
            margin: 0;
            padding: 0;
            border: none;
            box-shadow: 0 3px 7px rgba(0, 0, 0, 0.12), 0 12px 26px rgba(0, 0, 0, 0.14);
        }

        window.okp-framed-window.csd:backdrop {
            box-shadow: 0 3px 7px rgba(0, 0, 0, 0.08), 0 12px 26px rgba(0, 0, 0, 0.08);
        }

        window.okp-framed-window.csd.maximized,
        window.okp-framed-window.csd.fullscreen,
        window.okp-framed-window.csd.tiled,
        window.okp-framed-window.csd.is-tiled {
            box-shadow: none;
        }

        /* Draw over the content so even an opaque welcome surface cannot
           cover the outline. Keep the radius in sync with the video mask. */
        window.okp-framed-window:not(.maximized):not(.fullscreen):not(.tiled):not(.is-tiled) .okp-window-outline {
            border-radius: 14px;
            box-shadow: inset 0 0 0 1px alpha(@okp_light_border, 0.65);
        }

        /* Dialogs keep GTK's internal content and response layout. A CSS
           border draws above the window background without wrapping them. */
        window.okp-command-dialog:not(.maximized):not(.fullscreen):not(.tiled),
        window.okp-native-title.csd:not(.maximized):not(.fullscreen):not(.tiled) {
            border: 1px solid alpha(@okp_light_border, 0.65);
            border-radius: 14px;
        }

        window.okp-companion-window:not(.maximized):not(.fullscreen):not(.tiled),
        window.okp-companion-window:not(.maximized):not(.fullscreen):not(.tiled) .okp-settings-root,
        window.okp-companion-window:not(.maximized):not(.fullscreen):not(.tiled) .okp-media-info-card,
        window.okp-player-window:not(.maximized):not(.fullscreen),
        window.okp-player-window:not(.maximized):not(.fullscreen) .okp-root {
            border-radius: 14px;
        }

        window.okp-player-window.tiled,
        window.okp-player-window.is-tiled,
        window.okp-player-window.tiled .okp-root,
        window.okp-player-window.is-tiled .okp-root {
            border-radius: 0;
            box-shadow: none;
            outline: none;
        }

        window.okp-player-window.is-compact-mode,
        window.okp-player-window.is-compact-mode .okp-root {
            /* Keep in sync with COMPACT_SHELL_CORNER_RADIUS in mpv_bridge.rs:
               the native video plane cuts matching transparent corner arcs. */
            border-radius: 14px;
            background: @okp_bg;
        }

        /* The native Wayland video is a subsurface below GTK's parent surface.
           Compact chrome must keep that parent transparent or it paints an
           opaque black plane over paused and playing video. */
        window.okp-player-window.okp-native-video.is-compact-mode,
        window.okp-player-window.okp-native-video.is-compact-mode .okp-root.okp-native-video {
            background: transparent;
        }

        .okp-window-chrome {
            min-height: 42px;
            background: transparent;
        }

        .okp-window-title-scrim {
            min-height: 42px;
            background: linear-gradient(to bottom, rgba(0, 0, 0, 0.50), rgba(0, 0, 0, 0));
        }

        .okp-window-drag-zone {
            min-height: 42px;
            background: transparent;
        }

        .okp-player-window-controls {
            min-height: 42px;
            padding-right: 8px;
            background: transparent;
        }

        .okp-player-window-controls button,
        button.okp-player-window-control {
            min-width: 32px;
            min-height: 30px;
            margin: 6px 2px;
            padding: 0;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.84);
            font-size: 15px;
            font-weight: 400;
            transition: background-color 140ms ease, color 140ms ease;
        }

        .okp-window-media-icon {
            color: rgba(255, 255, 255, 0.90);
        }

        .okp-window-media-title {
            color: rgba(255, 255, 255, 0.95);
            font-size: 12.5px;
            font-weight: 500;
        }

        .okp-top-chrome-motion,
        .okp-video-nav-group {
            opacity: 1;
            transform: translate(0, 0);
            transition: opacity 180ms ease, transform 180ms ease;
        }

        .okp-top-chrome-motion.is-hidden,
        .okp-video-nav-group.is-hidden {
            opacity: 0;
            transform: translate(0, -10px);
        }

        .okp-root.is-reduced-motion .okp-top-chrome-motion,
        .okp-root.is-reduced-motion .okp-video-nav-group,
        .okp-root.is-reduced-motion .okp-chrome-revealer {
            transition: none;
        }

        .okp-player-window-controls button:hover,
        button.okp-player-window-control:hover {
            background: rgba(255, 255, 255, 0.14);
            color: rgba(255, 255, 255, 0.96);
        }

        .okp-player-window-controls button:active,
        button.okp-player-window-control:active {
            background: rgba(255, 255, 255, 0.18);
        }

        button.okp-player-window-pin.is-selected {
            background: alpha(@okp_dark_accent, 0.24);
            color: @okp_dark_link;
        }

        .okp-player-window-controls button:focus-visible,
        button.okp-player-window-control:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_dark_focus, 0.65);
        }

        button.okp-player-window-close:hover {
            background: alpha(@okp_danger_fill, 0.86);
            color: #ffffff;
        }

        .okp-resize-handle {
            background: transparent;
        }

        /* Edges end at the corners. Their hit areas never overlap so
           neither stacking order nor the direction of travel picks the axis. */
        .okp-resize-n, .okp-resize-s {
            min-height: 10px;
            margin: 0 26px;
        }
        .okp-resize-w, .okp-resize-e {
            min-width: 10px;
            margin: 26px 0;
        }
        .okp-resize-nw, .okp-resize-ne, .okp-resize-sw, .okp-resize-se {
            min-width: 26px;
            min-height: 26px;
        }
        .okp-resize-n.is-compact, .okp-resize-s.is-compact {
            min-height: 8px;
            margin: 0 16px;
        }
        .okp-resize-w.is-compact, .okp-resize-e.is-compact {
            min-width: 8px;
            margin: 16px 0;
        }
        .okp-resize-nw.is-compact, .okp-resize-ne.is-compact,
        .okp-resize-sw.is-compact, .okp-resize-se.is-compact {
            min-width: 16px;
            min-height: 16px;
        }

        .okp-video-plane {
            background: @okp_bg;
        }

        .okp-empty-surface {
            background: alpha(@okp_bg, 0.97);
        }

        .okp-empty-surface.is-preview-substrate {
            background: #050507;
        }

        .okp-empty-surface.is-preview-substrate.is-preview-bright {
            background: #f4f7fa;
        }
        .okp-empty-surface.has-media {
            background: transparent;
        }
        /* Playback-state overlays stay in-canvas and never replace the player with
         * a modal. Loading/paused do not capture input; the error card enables only
         * its own recovery actions. */
        .okp-media-state-overlay {
            background: transparent;
        }

        .okp-paused-cue {
            padding: 7px 12px;
            border-radius: 8px;
            background: rgba(22, 22, 25, 0.50);
            border: 1px solid rgba(255, 255, 255, 0.10);
            color: rgba(255, 255, 255, 0.72);
            font-size: 10.5px;
            font-weight: 700;
            letter-spacing: 0.08em;
        }

        .okp-loading-state {
            color: rgba(255, 255, 255, 0.88);
        }

        .okp-loading-ring {
            min-width: 34px;
            min-height: 34px;
            color: @okp_dark_link;
        }

        .okp-loading-label {
            color: rgba(255, 255, 255, 0.72);
            font-size: 12px;
            font-weight: 600;
        }

        .okp-error-card {
            min-width: 340px;
            padding: 22px 24px;
            border-radius: 12px;
            background: rgba(22, 22, 25, 0.88);
            border: 1px solid rgba(255, 255, 255, 0.12);
            box-shadow: 0 18px 46px rgba(0, 0, 0, 0.42);
        }

        .okp-error-icon {
            color: @okp_dark_danger;
            -gtk-icon-size: 24px;
        }

        .okp-error-title {
            color: rgba(255, 255, 255, 0.96);
            font-size: 16px;
            font-weight: 700;
        }

        .okp-error-body {
            color: rgba(255, 255, 255, 0.66);
            font-size: 12.5px;
        }

        button.okp-error-primary,
        button.okp-error-secondary {
            min-height: 32px;
            padding: 6px 12px;
            border-radius: 7px;
            box-shadow: none;
            font-size: 12px;
            font-weight: 650;
        }

        button.okp-error-primary {
            background: @okp_dark_accent;
            border: 1px solid @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-root.is-light button.okp-error-primary {
            background: @okp_light_accent;
            border-color: @okp_light_accent;
            color: @okp_light_on_accent;
        }

        button.okp-error-secondary {
            background: rgba(255, 255, 255, 0.08);
            border: 1px solid rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.88);
        }

        button.okp-error-primary:disabled {
            background: rgba(255, 255, 255, 0.08);
            border-color: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.34);
        }

        button.okp-error-primary:hover,
        button.okp-error-secondary:hover {
            opacity: 0.92;
        }

        button.okp-error-secondary:hover {
            background: rgba(255, 255, 255, 0.14);
        }

        button.okp-error-primary:active,
        button.okp-error-secondary:active {
            opacity: 0.82;
        }

        button.okp-error-primary:focus-visible,
        button.okp-error-secondary:focus-visible {
            outline: 2px solid @okp_dark_focus;
            outline-offset: 2px;
        }

        .okp-media-state-text {
            padding: 10px 22px;
            border-radius: 999px;
            background: rgba(13, 14, 18, 0.72);
            color: rgba(255, 255, 255, 0.92);
            font-size: 14px;
            font-weight: 600;
        }

        .okp-empty-actions {
            margin-top: 26px;
        }

        .okp-empty-primary-button,
        .okp-empty-secondary-button {
            min-height: 42px;
            padding: 8px 18px;
            border-radius: 8px;
            border: 1px solid transparent;
            box-shadow: none;
            font-size: 13.5px;
            font-weight: 650;
        }

        .okp-empty-primary-button {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-empty-primary-button:hover {
            background: @okp_dark_accent_hover;
        }

        .okp-empty-primary-button:active {
            background: @okp_dark_accent_pressed;
        }

        .okp-empty-primary-button:focus-visible,
        .okp-empty-secondary-button:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.55);
        }

        .okp-empty-secondary-button {
            background: rgba(255, 255, 255, 0.09);
            border-color: rgba(255, 255, 255, 0.14);
            color: rgba(255, 255, 255, 0.90);
        }

        .okp-empty-secondary-button:hover {
            background: rgba(255, 255, 255, 0.11);
            color: rgba(255, 255, 255, 0.96);
        }

        .okp-empty-secondary-button:active {
            background: rgba(255, 255, 255, 0.15);
        }

        .okp-empty-hint {
            margin-top: 20px;
            color: rgba(255, 255, 255, 0.52);
            font-size: 11.5px;
        }

        .okp-welcome-scroller,
        .okp-welcome-scroller > viewport {
            background: transparent;
        }

        .okp-welcome-first-run,
        .okp-welcome-private {
            min-width: 320px;
        }

        /* One Continue-watching card, which is the widest thing on this surface that cannot
         * be reflowed - everything else wraps or ellipsizes. A wider floor than that is a
         * minimum window width in disguise: the canvas gets it allocated inside a narrower
         * window and the overflow is cropped rather than compressed (#716). */
        .okp-welcome-recents {
            min-width: 194px;
        }

        .okp-welcome-recents-heading {
            min-height: 48px;
        }

        .okp-recents-mark {
            margin-top: 2px;
        }

        .okp-welcome-recents-title {
            color: rgba(255, 255, 255, 0.97);
            font-size: 30px;
            font-weight: 760;
        }

        .okp-welcome-recents-subtitle {
            margin-top: 6px;
            color: rgba(255, 255, 255, 0.70);
            font-size: 13.5px;
        }

        .okp-recents-shelf {
            margin-top: 18px;
        }

        .okp-recents-shelf > flowboxchild {
            padding: 0;
            border: none;
            background: transparent;
        }

        button.okp-recent-card {
            min-width: 194px;
            padding: 0;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.94);
        }

        button.okp-recent-card:hover {
            background: rgba(255, 255, 255, 0.055);
        }

        button.okp-recent-card:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.58);
        }

        .okp-history-thumbnail {
            border-radius: 8px;
            background: rgba(255, 255, 255, 0.05);
        }

        .okp-history-thumbnail-placeholder {
            border-radius: 8px;
            background: linear-gradient(135deg, @okp_dark_surface_raised, @okp_dark_surface);
            border: 1px solid rgba(255, 255, 255, 0.07);
        }

        .okp-history-thumbnail-icon {
            color: rgba(255, 255, 255, 0.30);
        }

        .okp-history-thumbnail-picture {
            border-radius: 8px;
        }

        progressbar.okp-recent-progress {
            min-height: 4px;
            margin: 0;
        }

        progressbar.okp-recent-progress trough {
            min-height: 4px;
            border: none;
            border-radius: 0 0 8px 8px;
            background: rgba(255, 255, 255, 0.24);
        }

        progressbar.okp-recent-progress progress {
            min-width: 0;
            min-height: 4px;
            border: none;
            border-radius: 999px;
            background: @okp_dark_accent;
        }

        .okp-recent-time-left {
            padding: 3px 7px;
            border-radius: 5px;
            background: rgba(0, 0, 0, 0.72);
            color: #ffffff;
            font-size: 10px;
            font-weight: 700;
        }

        .okp-recent-title {
            margin-top: 8px;
            color: rgba(255, 255, 255, 0.94);
            font-size: 13px;
            font-weight: 650;
        }

        .okp-recent-location {
            margin-top: 2px;
            color: rgba(255, 255, 255, 0.60);
            font-size: 11px;
        }

        .okp-recent-context {
            margin-top: 3px;
            color: rgba(255, 255, 255, 0.68);
            font-size: 11px;
        }

        .okp-welcome-footer {
            min-height: 38px;
            margin-top: 18px;
            padding-top: 10px;
            border-top: 1px solid rgba(255, 255, 255, 0.08);
        }

        button.okp-welcome-footer-button {
            min-height: 30px;
            padding: 4px 7px;
            border: none;
            border-radius: 7px;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.62);
        }

        button.okp-welcome-footer-button:hover {
            background: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.90);
        }

        .okp-welcome-footer-status {
            color: rgba(255, 255, 255, 0.54);
            font-size: 11px;
        }

        .okp-welcome-private-icon {
            margin-bottom: 12px;
            color: alpha(@okp_dark_link, 0.88);
        }

        .okp-welcome-private-title {
            color: rgba(255, 255, 255, 0.96);
            font-size: 22px;
            font-weight: 740;
        }

        .okp-welcome-private-body {
            margin-top: 8px;
            margin-bottom: 20px;
            color: rgba(255, 255, 255, 0.56);
            font-size: 13px;
            line-height: 1.45;
        }

        .okp-welcome-private .okp-empty-actions {
            margin-top: 12px;
        }

        .okp-history-page {
            background: transparent;
        }

        .okp-history-title {
            color: rgba(255, 255, 255, 0.97);
            font-size: 30px;
            font-weight: 760;
        }

        entry.okp-history-search {
            min-width: 220px;
            min-height: 38px;
            border-radius: 8px;
            border: 1px solid rgba(255, 255, 255, 0.10);
            background: rgba(255, 255, 255, 0.06);
            color: rgba(255, 255, 255, 0.92);
            box-shadow: none;
        }

        entry.okp-history-search:focus-within {
            border-color: alpha(@okp_dark_focus, 0.75);
            box-shadow: 0 0 0 1px alpha(@okp_dark_focus, 0.32);
        }

        .okp-history-subtitle {
            margin-top: 6px;
            color: rgba(255, 255, 255, 0.48);
            font-size: 13px;
        }

        .okp-history-private-banner {
            margin-top: 14px;
            padding: 10px 12px;
            border-radius: 8px;
            border: 1px solid rgba(255, 255, 255, 0.08);
            background: rgba(255, 255, 255, 0.045);
            color: rgba(255, 255, 255, 0.58);
            font-size: 12px;
        }

        .okp-history-result-caption {
            margin-top: 18px;
            margin-bottom: 8px;
            color: rgba(255, 255, 255, 0.40);
            font-size: 11px;
            font-weight: 650;
        }

        .okp-history-scroller,
        .okp-history-scroller > viewport {
            background: transparent;
        }

        .okp-history-rows {
            padding-bottom: 18px;
        }

        button.okp-history-row {
            padding: 9px 10px;
            border: none;
            border-radius: 7px;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.92);
        }

        button.okp-history-row:hover {
            background: rgba(255, 255, 255, 0.06);
        }

        button.okp-history-row:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_dark_focus, 0.62);
        }

        .okp-history-row-title {
            color: rgba(255, 255, 255, 0.92);
            font-size: 13px;
            font-weight: 650;
        }

        .okp-history-row-location {
            color: rgba(255, 255, 255, 0.39);
            font-size: 11px;
        }

        .okp-history-row-context,
        .okp-history-row-progress-label {
            color: rgba(255, 255, 255, 0.48);
            font-size: 11px;
        }

        .okp-history-row-progress-label {
            color: alpha(@okp_dark_link, 0.86);
            font-weight: 650;
        }

        progressbar.okp-history-row-progress {
            min-height: 3px;
            margin-top: 2px;
        }

        progressbar.okp-history-row-progress trough {
            min-height: 3px;
            border: none;
            border-radius: 3px;
            background: rgba(255, 255, 255, 0.10);
        }

        progressbar.okp-history-row-progress progress {
            min-width: 0;
            min-height: 3px;
            border: none;
            border-radius: 3px;
            background: @okp_dark_accent;
        }

        .okp-history-empty {
            min-height: 260px;
            color: rgba(255, 255, 255, 0.30);
        }

        .okp-history-empty-title {
            color: rgba(255, 255, 255, 0.56);
            font-size: 14px;
            font-weight: 650;
        }

        /* Canonical idle canvas and History takeover. The idle shell is neutral,
         * theme-aware, and full-window; playback remains on the dark video plane. */
        .okp-empty-surface {
            background: transparent;
        }

        .okp-idle-canvas {
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
        }

        .okp-idle-canvas.is-light {
            background: linear-gradient(135deg, @okp_light_canvas, @okp_light_surface_raised);
            color: @okp_light_text;
        }

        .okp-idle-canvas.is-dark {
            background: linear-gradient(135deg, @okp_dark_surface, @okp_dark_canvas);
            color: rgba(255, 255, 255, 0.94);
        }

        .okp-idle-canvas.is-preview-substrate {
            background: #050507;
        }

        .okp-idle-canvas.is-preview-substrate.is-preview-bright {
            background: #f4f7fa;
        }

        .okp-idle-titlebar {
            min-height: 34px;
            padding-left: 15px;
        }

        .is-light .okp-idle-titlebar-mark { color: @okp_light_accent; }
        .is-dark .okp-idle-titlebar-mark { color: @okp_dark_link; }

        .okp-idle-titlebar-text {
            font-size: 12.5px;
            font-weight: 600;
        }

        .is-light .okp-idle-titlebar-text { color: rgba(0, 0, 0, 0.72); }
        .is-dark .okp-idle-titlebar-text { color: rgba(255, 255, 255, 0.76); }

        .okp-idle-stack,
        .okp-idle-scroller,
        .okp-idle-scroller > viewport,
        .okp-history-scroller,
        .okp-history-scroller > viewport {
            background: transparent;
        }

        .okp-brand-tile {
            padding: 0;
            border-radius: 11px;
            background: transparent;
            box-shadow: 0 8px 22px alpha(@okp_light_accent, 0.24);
        }

        .okp-welcome-first-run {
            padding: 34px 24px;
        }

        .okp-welcome-brand-tile { margin-bottom: 13px; }

        .okp-first-run-title {
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 17px;
            font-weight: 600;
        }

        .is-light .okp-first-run-title { color: @okp_light_text; }
        .is-dark .okp-first-run-title { color: rgba(255, 255, 255, 0.94); }

        .okp-first-run-copy {
            margin-top: 5px;
            font-size: 12.5px;
        }

        .is-light .okp-first-run-copy { color: rgba(0, 0, 0, 0.52); }
        .is-dark .okp-first-run-copy { color: rgba(255, 255, 255, 0.58); }

        button.okp-first-run-drop-target,
        button.okp-welcome-drop-target {
            border: 1.5px dashed rgba(128, 128, 128, 0.48);
            box-shadow: none;
        }

        button.okp-first-run-drop-target {
            min-width: 280px;
            min-height: 70px;
            margin-top: 13px;
            padding: 12px 16px;
            border-radius: 10px;
        }

        /* The welcome drop target is allocated explicitly by the action row, so its width
         * at the canonical desktop layout comes from that allocation and not from this
         * floor. Keeping the first-run target's 280px here instead would make this button
         * the widest thing on the idle canvas and put a 378px floor under the whole window
         * - wider than a portrait fit on a 1366x768 laptop, which is how the canvas came to
         * be cropped inside its own window (#716). */
        button.okp-welcome-drop-target {
            min-width: 148px;
            min-height: 82px;
            padding: 0 16px;
            border-radius: 9px;
        }

        .is-light button.okp-first-run-drop-target,
        .is-light button.okp-welcome-drop-target {
            background: rgba(255, 255, 255, 0.52);
            color: rgba(0, 0, 0, 0.56);
        }

        .is-dark button.okp-first-run-drop-target,
        .is-dark button.okp-welcome-drop-target {
            background: rgba(255, 255, 255, 0.035);
            color: rgba(255, 255, 255, 0.58);
        }

        .okp-empty-surface.is-drop-target button.okp-first-run-drop-target,
        .okp-empty-surface.is-drop-target button.okp-welcome-drop-target {
            border-color: @okp_dark_accent;
            background: alpha(@okp_dark_accent, 0.12);
        }

        .okp-drop-primary {
            font-size: 12.5px;
            font-weight: 600;
        }

        .is-light .okp-first-run-drop-target .okp-drop-primary { color: @okp_light_link; }
        .is-dark .okp-first-run-drop-target .okp-drop-primary { color: @okp_dark_link; }

        .okp-drop-secondary {
            font-size: 11px;
        }

        .okp-welcome-recents {
            padding: 34px 32px 0;
        }

        .okp-welcome-recents-title {
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 30px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .is-light .okp-welcome-recents-title { color: @okp_light_text; }
        .is-dark .okp-welcome-recents-title { color: rgba(255, 255, 255, 0.94); }

        .okp-welcome-recents-subtitle {
            margin-top: 6px;
            font-size: 13.5px;
        }

        .is-light .okp-welcome-recents-subtitle { color: rgba(0, 0, 0, 0.52); }
        .is-dark .okp-welcome-recents-subtitle { color: rgba(255, 255, 255, 0.58); }

        .okp-recents-shelf {
            margin-top: 20px;
        }

        .okp-recents-shelf > flowboxchild {
            padding: 0;
            border: none;
            background: transparent;
        }

        button.okp-recent-card {
            min-width: 194px;
            padding: 6px;
            border: none;
            border-radius: 14px;
            background: transparent;
            box-shadow: none;
            transition: background-color 140ms ease;
        }

        button.okp-recents-history-button {
            min-width: 36px;
            min-height: 36px;
            padding: 0;
            border: none;
            border-radius: 18px;
            box-shadow: none;
        }

        .is-light button.okp-recents-history-button {
            background: rgba(0, 0, 0, 0.045);
            color: rgba(0, 0, 0, 0.52);
        }

        .is-dark button.okp-recents-history-button {
            background: rgba(255, 255, 255, 0.055);
            color: rgba(255, 255, 255, 0.58);
        }

        .is-light button.okp-recents-history-button:hover { background: rgba(0, 0, 0, 0.08); }
        .is-dark button.okp-recents-history-button:hover { background: rgba(255, 255, 255, 0.10); }

        .is-light button.okp-recent-card { color: @okp_light_text; }
        .is-dark button.okp-recent-card { color: rgba(255, 255, 255, 0.94); }

        .is-light button.okp-recent-card:hover { background: rgba(0, 0, 0, 0.045); }
        .is-dark button.okp-recent-card:hover { background: rgba(255, 255, 255, 0.055); }

        .okp-history-thumbnail { border-radius: 8px; }

        .is-light .okp-history-thumbnail-placeholder {
            background: linear-gradient(135deg, @okp_light_surface_raised, @okp_light_border_subtle);
            border: 1px solid rgba(0, 0, 0, 0.06);
        }

        .is-dark .okp-history-thumbnail-placeholder {
            background: linear-gradient(135deg, @okp_dark_surface_raised, @okp_dark_surface);
            border: 1px solid rgba(255, 255, 255, 0.07);
        }

        .okp-history-thumbnail.is-finished { opacity: 0.55; }

        progressbar.okp-recent-progress,
        progressbar.okp-history-thumb-progress {
            min-height: 4px;
            margin: 0;
        }

        progressbar.okp-recent-progress { min-width: 4px; }
        progressbar.okp-history-thumb-progress { min-width: 0; }

        progressbar.okp-recent-progress trough,
        progressbar.okp-history-thumb-progress trough {
            min-width: 0;
            min-height: 4px;
            border: none;
            border-radius: 999px;
            background: rgba(255, 255, 255, 0.30);
        }

        progressbar.okp-recent-progress progress,
        progressbar.okp-history-thumb-progress progress {
            min-width: 0;
            min-height: 4px;
            border: none;
            background: @okp_dark_accent;
        }

        .okp-recent-time-left {
            padding: 2px 6px;
            border-radius: 5px;
            background: rgba(0, 0, 0, 0.58);
            color: #ffffff;
            font-size: 10px;
            font-weight: 600;
        }

        .okp-recent-title {
            margin-top: 9px;
            font-size: 13px;
            font-weight: 500;
        }

        .is-light .okp-recent-title { color: @okp_light_text; }
        .is-dark .okp-recent-title { color: rgba(255, 255, 255, 0.92); }

        .okp-recent-location {
            margin-top: 2px;
            font-size: 11.5px;
        }

        .is-light .okp-recent-location { color: rgba(0, 0, 0, 0.46); }
        .is-dark .okp-recent-location { color: rgba(255, 255, 255, 0.48); }

        .okp-welcome-action-row {
            margin-top: 24px;
        }

        .okp-welcome-action-column {
            min-width: 132px;
            min-height: 84px;
        }

        button.okp-idle-primary-button,
        button.okp-idle-secondary-button {
            min-height: 36px;
            padding: 0 12px;
            border-radius: 7px;
            box-shadow: none;
            font-size: 12.5px;
            font-weight: 600;
        }

        button.okp-idle-primary-button {
            background: @okp_light_accent;
            border: 1px solid @okp_light_accent;
            color: @okp_light_on_accent;
        }

        button.okp-idle-primary-button:hover { background: @okp_light_accent_hover; }

        .is-light button.okp-idle-secondary-button {
            background: rgba(0, 0, 0, 0.045);
            border: 1px solid rgba(0, 0, 0, 0.08);
            color: @okp_light_text;
        }

        .is-dark button.okp-idle-secondary-button {
            background: rgba(255, 255, 255, 0.055);
            border: 1px solid rgba(255, 255, 255, 0.09);
            color: rgba(255, 255, 255, 0.90);
        }

        .okp-welcome-private {
            padding: 36px 24px;
        }

        .okp-private-hero-icon { color: @okp_dark_link; }

        .okp-private-hero-title {
            margin-top: 12px;
            font-size: 17px;
            font-weight: 600;
        }

        .okp-private-hero-copy {
            margin-top: 7px;
            font-size: 12.5px;
            line-height: 1.45;
        }

        .is-light .okp-private-hero-copy { color: rgba(0, 0, 0, 0.52); }
        .is-dark .okp-private-hero-copy { color: rgba(255, 255, 255, 0.56); }

        .okp-private-actions { margin-top: 20px; }

        .okp-idle-footer {
            min-height: 44px;
            padding: 4px 20px;
            border-top: 1px solid rgba(128, 128, 128, 0.18);
        }

        button.okp-idle-footer-button {
            min-height: 30px;
            padding: 4px 7px;
            border: none;
            border-radius: 7px;
            background: transparent;
            box-shadow: none;
        }

        .is-light button.okp-idle-footer-button { color: rgba(0, 0, 0, 0.52); }
        .is-dark button.okp-idle-footer-button { color: rgba(255, 255, 255, 0.56); }
        .is-light button.okp-idle-footer-button:hover { background: rgba(0, 0, 0, 0.05); }
        .is-dark button.okp-idle-footer-button:hover { background: rgba(255, 255, 255, 0.06); }

        .okp-idle-footer-status {
            font-size: 11px;
        }

        .is-light .okp-idle-footer-status { color: rgba(0, 0, 0, 0.40); }
        .is-dark .okp-idle-footer-status { color: rgba(255, 255, 255, 0.42); }
        .okp-idle-footer-status:not(.is-private) { color: @okp_light_text_muted; }

        .okp-history-page {
            padding: 30px 26px 40px;
        }

        .okp-history-header { min-height: 44px; }

        button.okp-history-back-button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            border: none;
            border-radius: 8px;
            box-shadow: none;
        }

        .is-light button.okp-history-back-button { background: rgba(0, 0, 0, 0.045); color: @okp_light_text; }
        .is-dark button.okp-history-back-button { background: rgba(255, 255, 255, 0.055); color: #ffffff; }

        .okp-history-title {
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 30px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .is-light .okp-history-title { color: @okp_light_text; }
        .is-dark .okp-history-title { color: rgba(255, 255, 255, 0.94); }

        entry.okp-history-search {
            min-width: 220px;
            min-height: 36px;
            border-radius: 8px;
            box-shadow: none;
        }

        /* Narrow History: the search yields width so Private session and its switch stay
         * inside the window's right margin at 440 px. */
        entry.okp-history-search.is-narrow {
            min-width: 96px;
        }

        .is-light entry.okp-history-search {
            background: rgba(0, 0, 0, 0.035);
            border: 1px solid rgba(0, 0, 0, 0.08);
            color: @okp_light_text;
        }

        .is-dark entry.okp-history-search {
            background: rgba(255, 255, 255, 0.05);
            border: 1px solid rgba(255, 255, 255, 0.09);
            color: rgba(255, 255, 255, 0.92);
        }

        .okp-history-subtitle {
            margin-top: 8px;
            font-size: 13.5px;
        }

        .is-light .okp-history-subtitle { color: rgba(0, 0, 0, 0.50); }
        .is-dark .okp-history-subtitle { color: rgba(255, 255, 255, 0.54); }

        .okp-history-divider { margin-top: 16px; }

        .okp-history-private-banner {
            margin-top: 16px;
            padding: 9px 13px;
            border-radius: 8px;
            font-size: 12px;
            font-weight: 500;
        }

        .is-light .okp-history-private-banner {
            background: rgba(0, 0, 0, 0.035);
            border: 1px solid rgba(0, 0, 0, 0.07);
            color: rgba(0, 0, 0, 0.52);
        }

        .is-dark .okp-history-private-banner {
            background: rgba(255, 255, 255, 0.045);
            border: 1px solid rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.56);
        }

        .okp-history-result-caption,
        .okp-history-bucket {
            margin-top: 20px;
            padding: 0 0 8px 0;
            font-size: 11px;
            font-weight: 600;
        }

        .okp-history-bucket { letter-spacing: 1px; }

        .is-light .okp-history-result-caption,
        .is-light .okp-history-bucket { color: rgba(0, 0, 0, 0.48); }
        .is-dark .okp-history-result-caption,
        .is-dark .okp-history-bucket { color: rgba(255, 255, 255, 0.48); }

        button.okp-history-row {
            margin-bottom: 4px;
            padding: 12px;
            border: none;
            border-radius: 7px;
            background: transparent;
            box-shadow: none;
        }

        menubutton.okp-history-row-actions > button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            border-radius: 7px;
        }

        .okp-history-actions-popover {
            min-width: 190px;
            padding: 6px;
        }

        button.okp-history-menu-action {
            min-height: 34px;
            padding: 6px 10px;
            border: none;
            border-radius: 6px;
            box-shadow: none;
        }

        .is-light button.okp-history-row { color: @okp_light_text; }
        .is-dark button.okp-history-row { color: rgba(255, 255, 255, 0.92); }
        .is-light button.okp-history-row:hover { background: rgba(0, 0, 0, 0.04); }
        .is-dark button.okp-history-row:hover { background: rgba(255, 255, 255, 0.05); }

        .okp-history-row-title { font-size: 13px; font-weight: 500; }
        .is-light .okp-history-row-title { color: @okp_light_text; }
        .is-dark .okp-history-row-title { color: rgba(255, 255, 255, 0.92); }
        .okp-history-row-location,
        .okp-history-row-when,
        .okp-history-progress-label,
        .okp-history-barely-label { font-size: 11.5px; }

        .okp-history-row-when,
        .okp-history-progress-label,
        .okp-history-barely-label {
            font-feature-settings: 'tnum';
        }

        .is-light .okp-history-row-location,
        .is-light .okp-history-row-when,
        .is-light .okp-history-barely-label { color: rgba(0, 0, 0, 0.42); }
        .is-dark .okp-history-row-location,
        .is-dark .okp-history-row-when,
        .is-dark .okp-history-barely-label { color: rgba(255, 255, 255, 0.42); }

        .okp-history-progress-label { color: @okp_light_accent; font-weight: 600; }

        .okp-history-finished-chip {
            padding: 3px 7px;
            border-radius: 6px;
            font-size: 10.5px;
            font-weight: 600;
        }

        .is-light .okp-history-finished-chip { background: rgba(0, 0, 0, 0.045); color: rgba(0, 0, 0, 0.52); }
        .is-dark .okp-history-finished-chip { background: rgba(255, 255, 255, 0.055); color: rgba(255, 255, 255, 0.56); }

        .okp-history-end-cap {
            margin-top: 26px;
            padding-top: 18px;
            border-top: 1px solid rgba(128, 128, 128, 0.18);
            font-size: 11px;
        }

        .is-light .okp-history-end-cap { color: rgba(0, 0, 0, 0.36); }
        .is-dark .okp-history-end-cap { color: rgba(255, 255, 255, 0.36); }

        .okp-idle-canvas.is-high-contrast {
            background: #000000;
            color: #ffffff;
        }

        .is-high-contrast .okp-idle-titlebar-text,
        .is-high-contrast .okp-history-title,
        .is-high-contrast .okp-history-subtitle,
        .is-high-contrast .okp-history-result-caption,
        .is-high-contrast .okp-history-bucket,
        .is-high-contrast .okp-history-row-title,
        .is-high-contrast .okp-history-row-location,
        .is-high-contrast .okp-history-row-when,
        .is-high-contrast .okp-history-progress-label,
        .is-high-contrast .okp-history-barely-label,
        .is-high-contrast .okp-history-end-cap,
        .is-high-contrast .okp-idle-footer-status,
        .is-high-contrast button.okp-idle-footer-button {
            color: #ffffff;
        }

        .is-high-contrast button.okp-history-back-button,
        .is-high-contrast entry.okp-history-search,
        .is-high-contrast .okp-history-finished-chip,
        .is-high-contrast button.okp-history-row {
            background: #000000;
            border: 1px solid #ffffff;
            color: #ffffff;
        }

        .is-high-contrast button.okp-history-row:hover,
        .is-high-contrast button.okp-history-row:focus-visible {
            background: #ffffff;
            color: #000000;
            box-shadow: none;
        }

        .is-high-contrast button.okp-history-row:hover .okp-history-row-title,
        .is-high-contrast button.okp-history-row:hover .okp-history-row-location,
        .is-high-contrast button.okp-history-row:hover .okp-history-row-when,
        .is-high-contrast button.okp-history-row:hover .okp-history-progress-label,
        .is-high-contrast button.okp-history-row:hover .okp-history-barely-label,
        .is-high-contrast button.okp-history-row:hover .okp-history-finished-chip,
        .is-high-contrast button.okp-history-row:focus-visible .okp-history-row-title,
        .is-high-contrast button.okp-history-row:focus-visible .okp-history-row-location,
        .is-high-contrast button.okp-history-row:focus-visible .okp-history-row-when,
        .is-high-contrast button.okp-history-row:focus-visible .okp-history-progress-label,
        .is-high-contrast button.okp-history-row:focus-visible .okp-history-barely-label,
        .is-high-contrast button.okp-history-row:focus-visible .okp-history-finished-chip {
            color: #000000;
        }

        .is-high-contrast .okp-history-divider,
        .is-high-contrast .okp-history-end-cap,
        .is-high-contrast .okp-idle-footer {
            border-color: #ffffff;
        }

        .is-high-contrast .okp-history-divider {
            background: #ffffff;
        }

        .is-high-contrast .okp-history-thumbnail-placeholder {
            background: #000000;
            border: 1px solid #ffffff;
        }

        .is-high-contrast progressbar.okp-history-thumb-progress trough {
            background: #000000;
            border: 1px solid #ffffff;
        }

        .is-high-contrast progressbar.okp-history-thumb-progress progress {
            background: #ffffff;
        }

        .okp-history-state-card {
            min-width: 360px;
            margin-top: 30px;
            padding: 34px 28px;
            border-radius: 12px;
        }

        .is-light .okp-history-state-card { background: rgba(255, 255, 255, 0.52); border: 1px solid rgba(0, 0, 0, 0.07); }
        .is-dark .okp-history-state-card { background: rgba(255, 255, 255, 0.035); border: 1px solid rgba(255, 255, 255, 0.08); }

        .okp-history-state-icon-wrap {
            min-width: 54px;
            min-height: 54px;
            border-radius: 14px;
            background: alpha(@okp_dark_accent, 0.12);
            color: @okp_light_accent;
        }

        .okp-history-state-title { font-size: 16px; font-weight: 600; }

        .okp-history-state-body { font-size: 12.5px; line-height: 1.55; }
        .is-light .okp-history-state-body { color: rgba(0, 0, 0, 0.50); }
        .is-dark .okp-history-state-body { color: rgba(255, 255, 255, 0.54); }

        button.okp-history-state-button {
            min-height: 34px;
            padding: 7px 18px;
            border-radius: 7px;
            background: @okp_light_accent;
            border: none;
            color: @okp_light_on_accent;
            font-size: 12px;
            font-weight: 600;
        }

        .okp-history-loading { margin-top: 18px; }
        .okp-history-skeleton-row { padding: 9px 12px; }
        .okp-history-skeleton-caption { min-width: 64px; min-height: 10px; margin: 0 12px 12px; border-radius: 4px; }
        .okp-history-skeleton-thumb { min-width: 64px; min-height: 36px; border-radius: 6px; }
        .okp-history-skeleton-line-1 { min-width: 280px; min-height: 11px; border-radius: 4px; }
        .okp-history-skeleton-line-2 { min-width: 170px; min-height: 9px; border-radius: 4px; }
        .is-light .okp-history-skeleton-caption,
        .is-light .okp-history-skeleton-thumb,
        .is-light .okp-history-skeleton-line-1,
        .is-light .okp-history-skeleton-line-2 { background: rgba(0, 0, 0, 0.08); }
        .is-dark .okp-history-skeleton-caption,
        .is-dark .okp-history-skeleton-thumb,
        .is-dark .okp-history-skeleton-line-1,
        .is-dark .okp-history-skeleton-line-2 { background: rgba(255, 255, 255, 0.08); }

        /* Audio lyrics overlay — an Apple-Music-style sheet over the (black) audio plane. The scrim
           is translucent so any embedded cover art shows dimly behind, the lines dim away from the
           active one, and the brand teal lands on the header so it reads at a glance. */
        .okp-lyrics-surface {
            background: alpha(@okp_bg, 0.90);
        }

        .okp-lyrics-content {
            margin: 48px 20px 96px 20px;
        }

        .okp-lyrics-topbar {
            padding: 0 4px;
        }

        button.okp-lyrics-tool-button,
        button.toggle.okp-lyrics-tool-button {
            min-height: 28px;
            padding: 4px 10px;
            border-radius: 7px;
            border: 1px solid rgba(255, 255, 255, 0.14);
            background: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.88);
            box-shadow: none;
            font-size: 12px;
            font-weight: 600;
        }

        button.okp-lyrics-tool-button:hover,
        button.toggle.okp-lyrics-tool-button:hover {
            background: rgba(255, 255, 255, 0.14);
        }

        button.okp-lyrics-tool-button.is-active,
        button.toggle.okp-lyrics-tool-button:checked {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-karaoke-strip {
            padding: 10px 14px;
            border-radius: 10px;
            border: 1px solid rgba(255, 255, 255, 0.12);
            background: rgba(255, 255, 255, 0.06);
        }

        .okp-karaoke-title {
            color: #ffffff;
            font-size: 12.5px;
            font-weight: 650;
        }

        .okp-karaoke-detail {
            color: rgba(255, 255, 255, 0.62);
            font-size: 11.5px;
        }

        .okp-karaoke-progress trough {
            min-height: 5px;
            border-radius: 3px;
            background: rgba(255, 255, 255, 0.12);
        }

        .okp-karaoke-progress progress {
            min-height: 5px;
            border-radius: 3px;
            background: @okp_dark_accent;
        }

        button.okp-karaoke-action,
        button.okp-karaoke-preset,
        button.toggle.okp-karaoke-segment {
            min-height: 26px;
            padding: 3px 10px;
            border-radius: 6px;
            border: 1px solid rgba(255, 255, 255, 0.14);
            background: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.88);
            box-shadow: none;
            font-size: 11.5px;
            font-weight: 600;
        }

        button.toggle.okp-karaoke-segment:checked {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-karaoke-vocal-label,
        .okp-karaoke-vocal-value {
            color: rgba(255, 255, 255, 0.72);
            font-size: 11.5px;
            font-weight: 600;
        }

        .okp-stage-surface {
            padding: 12px 8px;
        }

        .okp-stage-current {
            font-size: 28px;
            font-weight: 780;
            color: #ffffff;
        }

        .okp-stage-next {
            font-size: 19px;
            font-weight: 600;
            color: rgba(255, 255, 255, 0.46);
        }

        button.okp-stage-control,
        button.toggle.okp-stage-control {
            min-height: 28px;
            padding: 4px 10px;
            border-radius: 7px;
            border: 1px solid rgba(255, 255, 255, 0.14);
            background: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.88);
            box-shadow: none;
            font-size: 12px;
            font-weight: 600;
        }

        button.okp-stage-control.is-active,
        button.toggle.okp-stage-control:checked {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-lyrics-header {
            margin-bottom: 6px;
            color: alpha(@okp_dark_link, 0.90);
            font-size: 11px;
            font-weight: 760;
            letter-spacing: 2px;
        }

        .okp-lyrics-scroller {
            min-width: 0;
        }

        .okp-lyrics-list {
            padding: 40px 20px;
        }

        button.okp-lyrics-line {
            padding: 8px 14px;
            border: none;
            border-radius: 10px;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.44);
            font-size: 20px;
            font-weight: 500;
            transition: background-color 160ms ease, color 160ms ease;
        }

        button.okp-lyrics-line:hover {
            background: rgba(255, 255, 255, 0.06);
            color: rgba(255, 255, 255, 0.78);
        }

        button.okp-lyrics-line.is-gap {
            color: rgba(255, 255, 255, 0.24);
        }

        button.okp-lyrics-line.is-active {
            background: transparent;
            color: #ffffff;
            font-size: 20px;
            font-weight: 700;
        }

        button.okp-lyrics-line.is-active:hover {
            background: rgba(255, 255, 255, 0.06);
        }

        button.okp-lyrics-line:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.55);
        }

        .okp-lyrics-line-plain {
            padding: 7px 14px;
            color: rgba(255, 255, 255, 0.82);
            font-size: 16px;
            font-weight: 500;
        }

        .okp-lyrics-empty-icon {
            color: alpha(@okp_dark_link, 0.80);
        }

        .okp-lyrics-empty-text {
            margin-top: 4px;
            color: rgba(255, 255, 255, 0.56);
            font-size: 14px;
            font-weight: 500;
        }

        .okp-lyrics-empty-detail {
            color: rgba(255, 255, 255, 0.40);
            font-size: 12.5px;
        }

        .okp-lyrics-origin {
            margin-bottom: 6px;
            padding: 1px 7px;
            border-radius: 6px;
            background: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.56);
            font-size: 10px;
            font-weight: 700;
            letter-spacing: 1px;
        }

        button.okp-lyrics-action {
            min-height: 32px;
            margin-top: 8px;
            padding: 6px 16px;
            border-radius: 7px;
            box-shadow: none;
            font-size: 12px;
            font-weight: 650;
        }

        button.okp-lyrics-action.is-primary {
            background: @okp_dark_accent;
            border: 1px solid @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        button.okp-lyrics-action.is-primary:hover {
            background: @okp_dark_accent_hover;
        }

        button.okp-lyrics-action.is-secondary {
            background: rgba(255, 255, 255, 0.08);
            border: 1px solid rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.88);
        }

        .okp-chrome-revealer {
            opacity: 1;
            transform: translate(0, 0);
            transition: opacity 180ms ease, transform 200ms ease;
        }

        .okp-chrome-revealer.is-hidden {
            opacity: 0;
            transform: translate(0, 16px);
        }

        .okp-compact-motion {
            opacity: 1;
            transform: translate(0, 0);
            transition: opacity 180ms ease, transform 180ms ease;
        }

        .okp-compact-motion.is-hidden {
            opacity: 0;
            transform: translate(0, 8px);
        }

        .okp-compact-top-bar,
        .okp-compact-bottom-bar {
            min-height: 28px;
            padding: 6px 8px;
            border-radius: 14px;
            background: rgba(22, 22, 25, 0.56);
            border: 1px solid rgba(255, 255, 255, 0.14);
            box-shadow: 0 14px 40px rgba(0, 0, 0, 0.32);
        }

        .okp-compact-top-bar {
            background-image: radial-gradient(ellipse at top, rgba(0, 0, 0, 0.50), rgba(22, 22, 25, 0.56) 72%);
        }

        .okp-compact-bottom-bar {
            background-image: radial-gradient(ellipse at bottom, rgba(0, 0, 0, 0.50), rgba(22, 22, 25, 0.56) 72%);
        }

        button.okp-compact-button {
            min-width: 28px;
            min-height: 28px;
            padding: 0;
            border: 1px solid transparent;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.95);
            -gtk-icon-size: 16px;
        }

        button.okp-compact-button:hover {
            background: rgba(255, 255, 255, 0.12);
        }

        button.okp-compact-button:active {
            background: rgba(255, 255, 255, 0.18);
        }

        button.okp-compact-button:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.60);
        }

        button.okp-compact-close:hover {
            background: alpha(@okp_danger_fill, 0.86);
        }

        button.okp-compact-play {
            min-width: 42px;
            min-height: 42px;
            border-radius: 21px;
            background: rgba(22, 22, 25, 0.56);
            border: 1px solid rgba(255, 255, 255, 0.14);
            box-shadow: 0 6px 20px rgba(0, 0, 0, 0.40);
            -gtk-icon-size: 21px;
        }

        .okp-compact-title {
            color: rgba(255, 255, 255, 0.95);
            font-size: 11px;
            font-weight: 600;
        }

        .okp-compact-time {
            color: rgba(255, 255, 255, 0.82);
            font-size: 10px;
            font-weight: 500;
            font-feature-settings: 'tnum';
        }

        scale.okp-compact-seek {
            min-width: 80px;
            min-height: 20px;
            margin: 0;
            padding: 0;
        }

        scale.okp-compact-seek trough {
            min-height: 3px;
            border: none;
            border-radius: 2px;
            background: rgba(255, 255, 255, 0.30);
            box-shadow: none;
        }

        scale.okp-compact-seek highlight {
            min-width: 2px;
            min-height: 3px;
            border: none;
            border-radius: 2px;
            background: @okp_dark_accent;
        }

        scale.okp-compact-seek slider {
            min-width: 10px;
            min-height: 10px;
            margin: 0;
            border: none;
            border-radius: 6px;
            background: #ffffff;
            box-shadow: 0 1px 4px rgba(0, 0, 0, 0.45);
        }

        window.okp-player-window.is-high-contrast .okp-compact-top-bar,
        window.okp-player-window.is-high-contrast .okp-compact-bottom-bar,
        window.okp-player-window.is-reduced-transparency .okp-compact-top-bar,
        window.okp-player-window.is-reduced-transparency .okp-compact-bottom-bar {
            background: #161619;
            background-image: none;
            border-color: #ffffff;
            box-shadow: none;
        }

        .okp-root.is-reduced-motion .okp-compact-motion {
            transition: none;
        }

        .okp-bottom-scrim {
            background: linear-gradient(
                to top,
                rgba(0, 0, 0, 0.56) 0%,
                rgba(0, 0, 0, 0.22) 55%,
                rgba(0, 0, 0, 0) 100%
            );
        }

        .okp-controls {
            min-height: 32px;
            /* The adaptive OscBar owns the 7px/14px content inset in its own
             * allocation (issue #328), so the CSS padding is zeroed to avoid
             * double-insetting the controls. */
            padding: 0;
            border-radius: 14px;
            /* GTK 4 has no portable backdrop-filter. This 50% tint plus the
             * localized scrim is the deterministic fallback for the locked
             * 24-26px blur/saturation material used on platforms that support it. */
            background: rgba(22, 22, 25, 0.50);
            border: 1px solid rgba(255, 255, 255, 0.12);
            box-shadow: 0 12px 34px rgba(0, 0, 0, 0.34);
        }

        button.okp-control-button,
        menubutton.okp-control-button > button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            border-radius: 8px;
            border: 1px solid transparent;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.86);
            font-size: 12.5px;
            font-weight: 600;
        }

        button.okp-control-button:hover,
        menubutton.okp-control-button > button:hover {
            background: rgba(255, 255, 255, 0.11);
            color: rgba(255, 255, 255, 0.96);
        }

        button.okp-control-button:active,
        menubutton.okp-control-button > button:active,
        button.okp-control-button:checked,
        menubutton.okp-control-button > button:checked {
            background: alpha(@okp_dark_accent, 0.24);
            border-color: alpha(@okp_dark_accent, 0.42);
            color: rgba(255, 255, 255, 0.98);
        }

        button.okp-control-button:disabled,
        menubutton.okp-control-button > button:disabled {
            background: transparent;
            border-color: transparent;
            color: rgba(255, 255, 255, 0.50);
        }

        button.okp-control-button:focus-visible,
        menubutton.okp-control-button > button:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.55);
        }

        button.okp-play-button {
            min-width: 32px;
            border-radius: 8px;
            background: transparent;
            color: #ffffff;
            -gtk-icon-size: 22px;
        }

        button.okp-play-button:hover {
            background: rgba(255, 255, 255, 0.12);
        }

        button.okp-play-button:disabled {
            background: transparent;
            color: rgba(255, 255, 255, 0.68);
        }

        button.okp-transport-button {
            min-width: 32px;
            -gtk-icon-size: 17px;
        }

        button.okp-icon-button,
        menubutton.okp-icon-button > button {
            min-width: 32px;
            padding: 0;
        }

        button.okp-utility-button,
        menubutton.okp-utility-button > button {
            -gtk-icon-size: 19px;
        }

        menubutton.okp-speed-chip > button {
            min-width: 50px;
            padding: 0 8px;
            background: rgba(255, 255, 255, 0.14);
            color: rgba(255, 255, 255, 0.92);
            font-feature-settings: 'tnum';
        }

        .okp-control-button.is-selected {
            background: alpha(@okp_dark_accent, 0.22);
        }

        .okp-time-label {
            color: rgba(255, 255, 255, 0.85);
            font-size: 12.5px;
            font-weight: 500;
            font-feature-settings: 'tnum';
        }

        .okp-elapsed-time {
            min-width: 54px;
        }

        .okp-remaining-time {
            min-width: 62px;
        }

        .okp-status-toast {
            padding: 9px 14px;
            border-radius: 10px;
            background: rgba(22, 22, 25, 0.60);
            border: 1px solid rgba(255, 255, 255, 0.10);
            box-shadow: 0 14px 34px rgba(0, 0, 0, 0.42);
            color: rgba(255, 255, 255, 0.92);
            font-size: 13px;
            font-weight: 600;
        }

        .okp-status-toast-thumbnail {
            min-width: 64px;
            min-height: 36px;
            border-radius: 5px;
            background: #050608;
        }

        button.okp-status-toast-path {
            min-width: 0;
            min-height: 0;
            padding: 1px 2px;
            border: none;
            border-radius: 4px;
            background: transparent;
            box-shadow: none;
            color: @okp_dark_link;
            text-decoration-line: underline;
            text-decoration-color: alpha(@okp_dark_link, 0.72);
        }

        button.okp-status-toast-path:hover {
            background: rgba(255, 255, 255, 0.08);
            color: #ffffff;
        }

        button.okp-status-toast-path:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.62);
        }

        button.okp-status-toast-path:disabled {
            color: rgba(255, 255, 255, 0.58);
            text-decoration-color: rgba(255, 255, 255, 0.34);
        }

        .okp-update-action-surface {
            padding: 12px 14px;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
        }

        .okp-update-action-title {
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 13px;
            font-weight: 600;
        }

        .okp-update-action-detail {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
        }

        /* The repository setup commands (#725). Monospaced because they are
           commands to be read and pasted, not prose, and boxed so it is
           obvious where the block a user has to copy begins and ends. */
        .okp-update-setup-commands {
            color: rgba(0, 0, 0, 0.72);
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 11px;
            padding: 8px 10px;
            margin-top: 4px;
            border-radius: 6px;
            background: rgba(0, 0, 0, 0.04);
        }

        button.okp-update-primary-button {
            min-height: 30px;
            padding: 5px 14px;
            border-radius: 7px;
            border: none;
            background: @okp_light_accent;
            color: @okp_light_on_accent;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
            box-shadow: none;
        }

        button.okp-update-primary-button:hover {
            background: @okp_light_accent_hover;
        }

        button.okp-update-primary-button:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.35);
        }

        button.okp-update-primary-button:disabled {
            opacity: 0.64;
        }

        .okp-persistent-update {
            padding: 12px 14px;
            border-radius: 10px;
            background: rgba(22, 22, 25, 0.88);
            border: 1px solid rgba(255, 255, 255, 0.12);
            box-shadow: 0 14px 34px rgba(0, 0, 0, 0.42);
        }

        .okp-persistent-update .okp-update-action-title {
            color: rgba(255, 255, 255, 0.94);
        }

        .okp-persistent-update .okp-update-action-detail {
            color: rgba(255, 255, 255, 0.66);
        }

        .okp-persistent-update button.okp-settings-button {
            color: rgba(255, 255, 255, 0.88);
            background: rgba(255, 255, 255, 0.08);
            border-color: rgba(255, 255, 255, 0.12);
        }

        .okp-persistent-update button.okp-settings-button:hover {
            background: rgba(255, 255, 255, 0.14);
        }

        /* The seek bar's floor is the whole pill's floor: it is the only control
           that absorbs slack, so a wide minimum here is what pushed the bar past
           a portrait-fit window and got its tail clipped (#729). Keep this in
           step with TIMELINE_MIN_WIDTH in controls.rs. */
        .okp-timeline,
        .okp-seek {
            min-width: 48px;
            min-height: 20px;
        }

        .okp-timeline-rail {
            min-width: 48px;
            min-height: 20px;
        }

        scale.okp-seek trough {
            min-height: 4px;
            min-width: 0;
            margin: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        scale.okp-seek highlight {
            min-height: 4px;
            min-width: 0;
            margin: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        scale.okp-seek slider {
            min-width: 12px;
            min-height: 12px;
            margin: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        .okp-seek-preview {
            padding: 8px 10px;
            border-radius: 9px;
            background: rgba(14, 15, 18, 0.94);
            border: 1px solid rgba(255, 255, 255, 0.10);
            box-shadow: 0 12px 30px rgba(0, 0, 0, 0.40);
        }

        .okp-seek-preview-thumb {
            margin-bottom: 6px;
            border-radius: 5px;
            background: rgba(255, 255, 255, 0.08);
        }

        .okp-seek-preview-time {
            color: rgba(255, 255, 255, 0.92);
            font-size: 12px;
            font-weight: 700;
            font-feature-settings: 'tnum';
        }

        .okp-seek-preview-chapter {
            margin-top: 2px;
            color: rgba(255, 255, 255, 0.62);
            font-size: 11px;
        }

        .okp-volume-control,
        button.okp-volume-button {
            min-width: 34px;
            min-height: 34px;
        }

        button.okp-volume-button {
            padding: 0;
            margin: 0;
            border: none;
            border-radius: 6px;
            background: transparent;
            box-shadow: none;
        }

        button.okp-volume-button:hover,
        button.okp-volume-button:focus-visible {
            background: rgba(255, 255, 255, 0.10);
        }

        .okp-volume-icon {
            color: rgba(255, 255, 255, 0.86);
            -gtk-icon-size: 18px;
        }

        .okp-volume-wick {
            min-width: 18px;
            min-height: 3px;
            margin-top: -2px;
        }

        .okp-volume-control.is-boosted .okp-volume-icon {
            color: #ffffff;
        }

        .okp-volume-control.is-muted .okp-volume-icon {
            color: rgba(255, 255, 255, 0.50);
        }

        popover.okp-volume-popover,
        popover.okp-volume-popover > contents {
            padding: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        popover.okp-volume-popover > arrow {
            min-width: 0;
            min-height: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        .okp-volume-capsule {
            padding: 9px 13px;
            border-radius: 13px;
            background: rgba(28, 28, 32, 0.72);
            border: 1px solid rgba(255, 255, 255, 0.13);
            box-shadow: 0 14px 34px rgba(0, 0, 0, 0.42);
            opacity: 0;
            transform: translate(0, 6px) scale(0.96);
            transition: opacity 150ms cubic-bezier(0.25, 0.1, 0.25, 1), transform 150ms cubic-bezier(0.25, 0.1, 0.25, 1);
        }

        .okp-volume-capsule.is-open {
            opacity: 1;
            transform: translate(0, 0) scale(1);
        }

        .okp-volume-capsule.is-closing {
            transition: opacity 120ms cubic-bezier(0.25, 0.1, 0.25, 1), transform 120ms cubic-bezier(0.25, 0.1, 0.25, 1);
        }

        .okp-volume-capsule.reduce-motion {
            transition: none;
        }

        .okp-volume-track-stack,
        .okp-volume-track,
        scale.okp-volume-slider {
            min-width: 122px;
            min-height: 14px;
        }

        scale.okp-volume-slider {
            padding: 0;
            margin: 0;
        }

        scale.okp-volume-slider trough,
        scale.okp-volume-slider highlight {
            min-width: 0;
            min-height: 6px;
            padding: 0;
            margin: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        scale.okp-volume-slider slider {
            min-width: 14px;
            min-height: 14px;
            margin: 0;
            border: none;
            border-radius: 7px;
            background: rgba(255, 255, 255, 0.98);
            box-shadow: 0 2px 8px rgba(0, 0, 0, 0.46);
        }

        .okp-volume-capsule.is-boosted scale.okp-volume-slider slider {
            background: rgba(255, 255, 255, 0.96);
        }

        .okp-volume-capsule.is-muted scale.okp-volume-slider slider {
            opacity: 0.54;
        }

        .okp-volume-readout-stack,
        button.okp-volume-readout,
        entry.okp-volume-readout-input {
            min-width: 48px;
            min-height: 26px;
        }

        button.okp-volume-readout {
            padding: 0 2px;
            border: none;
            background: transparent;
            box-shadow: none;
            color: rgba(255, 255, 255, 0.94);
            font-size: 12px;
            font-weight: 700;
            font-feature-settings: 'tnum';
        }

        button.okp-volume-readout:hover,
        button.okp-volume-readout:focus-visible {
            background: rgba(255, 255, 255, 0.09);
        }

        .okp-volume-capsule.is-boosted button.okp-volume-readout {
            color: @okp_dark_text;
        }

        .okp-volume-capsule.is-muted button.okp-volume-readout {
            color: alpha(@okp_dark_text, 0.52);
        }

        entry.okp-volume-readout-input {
            padding: 2px 5px;
            border-radius: 5px;
            background: rgba(255, 255, 255, 0.10);
            border: 1px solid @okp_dark_accent;
            color: rgba(255, 255, 255, 0.96);
            font-size: 12px;
            font-feature-settings: 'tnum';
        }

        .okp-up-next-panel {
            border-radius: 12px 0 0 12px;
            background: rgba(244, 244, 244, 0.96);
            border-style: solid;
            border-color: rgba(0, 0, 0, 0.12);
            border-width: 1px 0 1px 1px;
            box-shadow: -18px 18px 48px rgba(0, 0, 0, 0.30);
        }

        .okp-side-panel-header {
            padding: 14px 8px 6px 14px;
        }

        .okp-side-panel-tabs {
            padding: 3px;
            border-radius: 8px;
            background: rgba(0, 0, 0, 0.08);
        }

        button.okp-side-panel-tab {
            min-height: 28px;
            padding: 0 16px;
            border-radius: 6px;
            border: none;
            background: transparent;
            box-shadow: none;
            color: rgba(0, 0, 0, 0.50);
            font-size: 12.5px;
            font-weight: 650;
        }

        button.okp-side-panel-tab:hover {
            background: rgba(255, 255, 255, 0.55);
            color: rgba(0, 0, 0, 0.74);
        }

        button.okp-side-panel-tab.is-selected {
            background: rgba(255, 255, 255, 0.96);
            color: @okp_light_link;
            box-shadow: 0 1px 4px rgba(0, 0, 0, 0.16);
        }

        button.okp-side-panel-tab:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.6);
        }

        button.okp-side-panel-close {
            min-width: 30px;
            min-height: 30px;
            padding: 0;
            border: none;
            border-radius: 6px;
            background: transparent;
            color: rgba(0, 0, 0, 0.46);
            box-shadow: none;
        }

        button.okp-side-panel-close:hover {
            background: rgba(0, 0, 0, 0.07);
            color: rgba(0, 0, 0, 0.74);
        }

        button.okp-side-panel-close:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.6);
        }

        .okp-up-next-list {
            margin: 0 8px 10px 8px;
            background: transparent;
        }

        .okp-up-next-list row,
        .okp-up-next-list row:focus,
        .okp-up-next-list row:selected,
        .okp-up-next-list row:active {
            background: transparent;
            outline: none;
            outline-width: 0;
        }

        .okp-up-next-list row:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1.5px alpha(@okp_dark_accent, 0.72);
        }

        .okp-panel-heading-row {
            padding: 6px 12px 4px 12px;
        }

        .okp-panel-heading {
            color: rgba(0, 0, 0, 0.42);
            font-size: 11px;
            font-weight: 720;
        }

        .okp-up-next-list row.okp-panel-empty-row {
            min-height: 88px;
            margin: 4px 6px 8px 6px;
            padding: 20px 18px;
            border-radius: 8px;
            background: rgba(255, 255, 255, 0.44);
            border: 1px dashed rgba(0, 0, 0, 0.18);
        }

        .okp-panel-empty {
            color: rgba(0, 0, 0, 0.58);
            font-size: 12.5px;
        }

        .okp-panel-caption-row {
            padding: 0 12px 6px 12px;
        }

        .okp-panel-caption {
            color: rgba(0, 0, 0, 0.48);
            font-size: 11.5px;
        }

        .okp-up-next-row {
            min-height: 40px;
            margin: 1px 0;
            padding: 7px 8px;
            border-radius: 6px;
            border: 1px solid transparent;
            background: transparent;
            color: rgba(0, 0, 0, 0.78);
        }

        .okp-chapter-row {
            min-height: 44px;
            margin: 2px 2px;
            padding: 7px 10px;
            border-radius: 10px;
            outline: none;
        }

        .okp-chapter-index {
            min-width: 20px;
            color: @okp_dark_text_muted;
            font-size: 11.5px;
            font-weight: 600;
            font-feature-settings: 'tnum';
        }

        .okp-chapter-current-rail {
            min-width: 3px;
            min-height: 28px;
            border-radius: 2px;
            background: @okp_dark_accent;
            opacity: 0;
        }

        .okp-chapter-current-rail.is-current {
            opacity: 1;
        }

        .okp-chapter-thumb {
            min-width: 64px;
            min-height: 36px;
            border-radius: 6px;
            background: rgba(0, 0, 0, 0.35);
            border: 1px solid rgba(255, 255, 255, 0.14);
        }

        .okp-bookmark-row .okp-bookmark-icon {
            color: alpha(@okp_light_link, 0.92);
        }

        .okp-up-next-list row.okp-interval-row {
            background: alpha(@okp_light_accent, 0.045);
            border-style: dashed;
            border-color: rgba(0, 0, 0, 0.13);
        }

        .okp-interval-row .okp-interval-icon {
            color: rgba(0, 0, 0, 0.42);
        }

        .okp-interval-row .okp-up-next-marker {
            color: rgba(0, 0, 0, 0.52);
        }

        .okp-up-next-list row.okp-detect-row {
            min-height: 52px;
            margin: 2px 6px 8px 6px;
            background: alpha(@okp_light_accent, 0.11);
            border-color: alpha(@okp_light_accent, 0.40);
            color: @okp_light_link;
        }

        .okp-up-next-list row.okp-detect-row:hover {
            background: alpha(@okp_light_accent, 0.17);
            border-color: alpha(@okp_light_accent, 0.62);
            color: @okp_light_link;
        }

        .okp-detect-row .okp-detect-icon {
            color: @okp_light_accent;
        }

        .okp-detect-subtitle {
            color: rgba(0, 0, 0, 0.52);
            font-size: 11px;
        }

        .okp-detect-status-row {
            margin: 2px 6px 8px 6px;
            padding: 9px 10px;
            border-radius: 6px;
            background: rgba(255, 255, 255, 0.44);
            border: 1px dashed rgba(0, 0, 0, 0.16);
        }

        .okp-detect-status-icon {
            color: rgba(0, 0, 0, 0.40);
        }

        .okp-detect-status {
            color: rgba(0, 0, 0, 0.58);
            font-size: 12px;
        }

        .okp-up-next-list row.okp-interval-row:focus-visible,
        .okp-up-next-list row.okp-detect-row:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 2px alpha(@okp_light_focus, 0.58);
        }

        .okp-up-next-list row.okp-add-bookmark-row {
            margin-top: 6px;
            background: @okp_light_accent;
            border-color: @okp_light_accent;
            color: @okp_light_on_accent;
            font-weight: 650;
        }

        .okp-up-next-list row.okp-add-bookmark-row:hover {
            background: @okp_light_accent_hover;
            border-color: @okp_light_accent_hover;
            color: @okp_light_on_accent;
        }

        .okp-add-bookmark-row .okp-add-bookmark-icon {
            color: @okp_light_on_accent;
        }

        .okp-up-next-list row.okp-add-files-row {
            min-height: 70px;
            margin: 6px;
            background: rgba(255, 255, 255, 0.44);
            border-style: dashed;
            border-color: alpha(@okp_light_accent, 0.42);
            color: @okp_light_link;
            font-weight: 650;
        }

        .okp-up-next-list row.okp-add-files-row:hover {
            background: alpha(@okp_light_accent, 0.12);
            border-color: alpha(@okp_light_accent, 0.64);
            color: @okp_light_link;
        }

        .okp-add-files-row .okp-add-files-icon {
            color: alpha(@okp_light_link, 0.92);
        }

        /* The lone now-playing card at the top of a short queue has no reorder /
           remove controls, so give it a touch more breathing room than a regular
           queue row so it reads as a pinned card rather than a stripped row. */
        .okp-up-next-list row.okp-now-playing-pinned-row {
            min-height: 50px;
            margin: 6px 6px 10px 6px;
            padding: 8px;
            border-radius: 8px;
            background: alpha(@okp_light_accent, 0.12);
            color: @okp_light_link;
        }

        .okp-now-playing-thumb {
            min-width: 54px;
            min-height: 34px;
            border-radius: 5px;
            background: linear-gradient(135deg, @okp_dark_surface_raised, @okp_light_accent);
            color: rgba(255, 255, 255, 0.56);
        }

        .okp-now-playing-title {
            color: @okp_light_link;
            font-size: 12.5px;
            font-weight: 650;
        }

        .okp-now-playing-state {
            color: @okp_light_accent;
            font-size: 10.5px;
            font-weight: 650;
        }

        .okp-up-next-row.is-current .okp-chapter-thumb {
            border-color: alpha(@okp_light_accent, 0.55);
        }

        .okp-up-next-row:hover {
            background: rgba(0, 0, 0, 0.055);
        }

        .okp-up-next-row.is-current {
            background: alpha(@okp_light_accent, 0.10);
            border-color: alpha(@okp_light_accent, 0.18);
            color: @okp_light_link;
        }

        .okp-up-next-row.is-behind {
            background: transparent;
            color: rgba(0, 0, 0, 0.42);
        }

        .okp-up-next-row.is-behind:hover {
            background: rgba(0, 0, 0, 0.04);
            color: rgba(0, 0, 0, 0.62);
        }

        .okp-up-next-row.is-behind .okp-up-next-source-icon {
            opacity: 0.55;
        }

        .okp-up-next-row.is-drop-target {
            background: alpha(@okp_light_accent, 0.22);
            border-color: alpha(@okp_light_accent, 0.62);
        }

        .okp-up-next-drag-handle {
            min-width: 18px;
            color: rgba(0, 0, 0, 0.24);
        }

        .okp-up-next-drag-handle-icon {
            -gtk-icon-size: 16px;
        }

        .okp-up-next-row:hover .okp-up-next-drag-handle,
        .okp-up-next-row.is-drop-target .okp-up-next-drag-handle {
            color: rgba(0, 0, 0, 0.64);
        }

        .okp-up-next-lane {
            min-width: 42px;
        }

        .okp-up-next-index {
            min-width: 22px;
            color: rgba(0, 0, 0, 0.40);
            font-size: 11px;
            font-weight: 620;
            font-feature-settings: 'tnum';
        }

        .okp-up-next-watched-icon {
            color: @okp_light_accent;
        }

        .okp-up-next-source-icon {
            color: rgba(0, 0, 0, 0.46);
        }

        .okp-up-next-row.is-current .okp-up-next-source-icon {
            color: @okp_light_link;
        }

        .okp-now-badge {
            padding: 1px 7px;
            border-radius: 999px;
            background: @okp_light_accent;
            color: @okp_light_on_accent;
            font-size: 9.5px;
            font-weight: 800;
            letter-spacing: 0;
        }

        .okp-next-badge {
            padding: 1px 7px;
            border-radius: 999px;
            background: alpha(@okp_light_accent, 0.18);
            color: alpha(@okp_light_link, 0.98);
            font-size: 9.5px;
            font-weight: 760;
            letter-spacing: 0;
        }

        .okp-up-next-marker {
            color: rgba(0, 0, 0, 0.45);
            font-size: 11px;
            font-weight: 560;
            font-feature-settings: 'tnum';
        }

        .okp-up-next-row.is-current .okp-up-next-marker {
            color: @okp_light_link;
        }

        .okp-up-next-file {
            color: inherit;
            font-size: 13px;
        }

        menubutton.okp-up-next-actions-menu > button {
            min-width: 26px;
            min-height: 26px;
            padding: 0;
            border: none;
            border-radius: 5px;
            background: transparent;
            color: rgba(0, 0, 0, 0.42);
            box-shadow: none;
        }

        menubutton.okp-up-next-actions-menu > button:hover {
            background: rgba(0, 0, 0, 0.07);
            color: rgba(0, 0, 0, 0.72);
        }

        .okp-up-next-actions-popover {
            min-width: 142px;
            padding: 6px;
            background: @okp_light_surface;
        }

        button.okp-up-next-menu-action {
            min-height: 30px;
            padding: 5px 8px;
            border: none;
            border-radius: 5px;
            background: transparent;
            color: rgba(0, 0, 0, 0.78);
            box-shadow: none;
        }

        button.okp-up-next-menu-action:hover {
            background: rgba(0, 0, 0, 0.07);
        }

        button.okp-up-next-action-button {
            min-width: 24px;
            min-height: 24px;
            padding: 0;
            border: none;
            border-radius: 5px;
            background: transparent;
            box-shadow: none;
            color: rgba(0, 0, 0, 0.46);
        }

        button.okp-up-next-action-button:hover {
            background: rgba(0, 0, 0, 0.07);
            color: rgba(0, 0, 0, 0.78);
        }

        button.okp-up-next-action-button:disabled {
            color: rgba(0, 0, 0, 0.18);
        }

        .okp-up-next-panel scrolledwindow {
            background: transparent;
        }

        .okp-up-next-panel scrollbar,
        .okp-up-next-panel scrollbar trough {
            background: transparent;
            border: none;
        }

        .okp-up-next-panel scrollbar slider {
            min-width: 4px;
            border-radius: 999px;
            background: rgba(0, 0, 0, 0.22);
        }

        .okp-track-popover-content {
            padding: 8px;
            background: @okp_light_surface;
            color: @okp_light_text;
        }

        .okp-track-popover-content.okp-speed-popover {
            padding: 6px;
        }

        popover.okp-track-popover {
            padding: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        popover.okp-track-popover > contents,
        popover.okp-track-popover contents {
            padding: 0;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.16);
            box-shadow: 0 12px 34px rgba(0, 0, 0, 0.26);
        }

        popover.okp-track-popover arrow {
            min-width: 0;
            min-height: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        .okp-command-surface {
            padding: 6px;
            background: @okp_light_surface;
        }

        entry.okp-command-search {
            min-height: 24px;
            margin: 0 0 6px 0;
            padding: 4px 10px 4px 0;
            border-radius: 6px;
            border: 1px solid rgba(0, 0, 0, 0.10);
            background: rgba(0, 0, 0, 0.035);
            color: alpha(@okp_light_text, 0.92);
            box-shadow: none;
            font-size: 12px;
        }

        entry.okp-command-search > image {
            margin: 0 6px 0 8px;
            color: alpha(@okp_light_text, 0.48);
        }

        entry.okp-command-search > text > placeholder {
            color: alpha(@okp_light_text, 0.48);
        }

        entry.okp-command-search:hover {
            background: rgba(0, 0, 0, 0.055);
            border-color: rgba(0, 0, 0, 0.14);
        }

        entry.okp-command-search:focus-within {
            border-color: alpha(@okp_light_focus, 0.62);
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.20);
            background: rgba(0, 0, 0, 0.045);
        }

        entry.okp-command-search:disabled {
            background: rgba(0, 0, 0, 0.02);
            border-color: rgba(0, 0, 0, 0.06);
            color: alpha(@okp_light_text, 0.42);
        }

        entry.okp-command-search:disabled > image {
            color: alpha(@okp_light_text, 0.30);
        }

        .okp-command-scroll,
        .okp-command-results {
            background: transparent;
        }

        .okp-command-group-title {
            margin: 10px 8px 4px 8px;
            color: alpha(@okp_light_text, 0.50);
            font-size: 10px;
            font-weight: 720;
            letter-spacing: 0.04em;
        }

        separator.okp-command-separator {
            min-height: 1px;
            margin: 4px 8px;
            background: alpha(@okp_light_text, 0.12);
        }

        button.okp-command-row {
            min-height: 26px;
            padding: 3px 8px;
            border-radius: 6px;
            border: 1px solid transparent;
            background: transparent;
            box-shadow: none;
            color: alpha(@okp_light_text, 0.88);
            font-size: 12px;
        }

        button.okp-command-row:hover {
            background: rgba(0, 0, 0, 0.055);
            color: @okp_light_text;
        }

        button.okp-command-row:active {
            background: rgba(0, 0, 0, 0.09);
        }

        button.okp-command-row.is-selected {
            background: alpha(@okp_light_accent, 0.11);
            border-color: alpha(@okp_light_accent, 0.20);
            color: @okp_light_link;
        }

        button.okp-command-row:disabled {
            background: transparent;
            border-color: transparent;
            color: alpha(@okp_light_text, 0.34);
        }

        button.okp-command-row:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.72);
        }

        button.okp-command-back-row {
            margin-bottom: 4px;
            font-weight: 700;
        }

        .okp-command-submenu-arrow {
            color: alpha(@okp_light_text, 0.46);
        }

        .okp-command-row-label {
            color: inherit;
        }

        .okp-command-shortcut {
            color: alpha(@okp_light_text, 0.46);
            font-size: 10.5px;
            font-feature-settings: 'tnum';
        }

        .okp-command-no-results {
            min-height: 116px;
            padding: 28px 18px;
        }

        .okp-command-no-results-title {
            color: alpha(@okp_light_text, 0.84);
            font-size: 13px;
            font-weight: 650;
        }

        .okp-command-no-results-hint {
            color: alpha(@okp_light_text, 0.48);
            font-size: 11.5px;
        }

        popover.okp-command-popover.is-dark > contents,
        popover.okp-command-popover.is-dark contents,
        popover.okp-command-popover.is-dark .okp-command-surface {
            background: @okp_dark_surface_raised;
            border-color: rgba(255, 255, 255, 0.11);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search {
            background: rgba(255, 255, 255, 0.055);
            border-color: rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.92);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search > image {
            color: rgba(255, 255, 255, 0.48);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search > text > placeholder {
            color: rgba(255, 255, 255, 0.48);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search:hover {
            background: rgba(255, 255, 255, 0.075);
            border-color: rgba(255, 255, 255, 0.16);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search:focus-within {
            border-color: alpha(@okp_dark_focus, 0.62);
            box-shadow: inset 0 0 0 1px alpha(@okp_dark_focus, 0.22);
            background: rgba(255, 255, 255, 0.065);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search:disabled {
            background: rgba(255, 255, 255, 0.03);
            border-color: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.42);
        }

        popover.okp-command-popover.is-dark entry.okp-command-search:disabled > image {
            color: rgba(255, 255, 255, 0.30);
        }

        popover.okp-command-popover.is-high-contrast entry.okp-command-search {
            min-height: 24px;
            border: 1px solid #000000;
            background: #ffffff;
            color: #000000;
        }

        popover.okp-command-popover.is-high-contrast entry.okp-command-search > image {
            color: #000000;
        }

        popover.okp-command-popover.is-high-contrast entry.okp-command-search > text > placeholder {
            color: #000000;
        }

        popover.okp-command-popover.is-high-contrast entry.okp-command-search:hover {
            background: #f0f0f0;
        }

        popover.okp-command-popover.is-high-contrast entry.okp-command-search:focus-within {
            border-color: #000000;
            box-shadow: inset 0 0 0 1px #000000;
            background: #ffffff;
        }

        popover.okp-command-popover.is-high-contrast entry.okp-command-search:disabled {
            background: #e8e8e8;
            border-color: #000000;
            color: #000000;
        }

        popover.okp-command-popover.is-dark.is-high-contrast entry.okp-command-search,
        popover.okp-command-popover.is-high-contrast.is-dark entry.okp-command-search {
            background: #000000;
            border-color: #ffffff;
            color: #ffffff;
        }

        popover.okp-command-popover.is-dark.is-high-contrast entry.okp-command-search > image,
        popover.okp-command-popover.is-high-contrast.is-dark entry.okp-command-search > image {
            color: #ffffff;
        }

        popover.okp-command-popover.is-dark.is-high-contrast entry.okp-command-search > text > placeholder,
        popover.okp-command-popover.is-high-contrast.is-dark entry.okp-command-search > text > placeholder {
            color: #ffffff;
        }

        popover.okp-command-popover.is-dark.is-high-contrast entry.okp-command-search:hover,
        popover.okp-command-popover.is-high-contrast.is-dark entry.okp-command-search:hover {
            background: #1a1a1a;
        }

        popover.okp-command-popover.is-dark.is-high-contrast entry.okp-command-search:focus-within,
        popover.okp-command-popover.is-high-contrast.is-dark entry.okp-command-search:focus-within {
            border-color: #ffffff;
            box-shadow: inset 0 0 0 1px #ffffff;
            background: #000000;
        }

        popover.okp-command-popover.is-dark .okp-command-group-title,
        popover.okp-command-popover.is-dark .okp-command-shortcut,
        popover.okp-command-popover.is-dark .okp-command-no-results-hint {
            color: rgba(255, 255, 255, 0.48);
        }

        popover.okp-command-popover.is-dark button.okp-command-row {
            color: rgba(255, 255, 255, 0.88);
        }

        popover.okp-command-popover.is-dark button.okp-command-row:hover {
            background: rgba(255, 255, 255, 0.075);
            color: #ffffff;
        }

        popover.okp-command-popover.is-dark button.okp-command-row:active {
            background: rgba(255, 255, 255, 0.12);
        }

        popover.okp-command-popover.is-dark button.okp-command-row.is-selected {
            background: alpha(@okp_dark_accent, 0.16);
            border-color: alpha(@okp_dark_accent, 0.25);
            color: @okp_dark_link;
        }

        popover.okp-command-popover.is-dark button.okp-command-row:disabled {
            color: rgba(255, 255, 255, 0.30);
        }

        popover.okp-command-popover.is-dark separator.okp-command-separator {
            background: rgba(255, 255, 255, 0.12);
        }

        popover.okp-command-popover.is-dark .okp-command-submenu-arrow {
            color: rgba(255, 255, 255, 0.48);
        }

        popover.okp-command-popover.is-dark .okp-command-no-results-title {
            color: rgba(255, 255, 255, 0.86);
        }

        .okp-track-popover-scroll {
            background: @okp_light_surface;
        }

        .okp-track-popover-title {
            min-height: 24px;
            margin: 0 6px 4px 6px;
            color: @okp_light_text;
            font-size: 12.5px;
            font-weight: 700;
        }

        .okp-track-group-title {
            margin: 10px 4px 4px 4px;
            color: alpha(@okp_light_text, 0.58);
            font-size: 10.5px;
            font-weight: 720;
        }

        .okp-track-subgroup-title {
            margin: 6px 4px 2px 4px;
            color: alpha(@okp_light_text, 0.52);
            font-size: 10px;
            font-weight: 640;
        }

        button.okp-track-row {
            min-height: 32px;
            padding: 5px 7px;
            border-radius: 4px;
            background: transparent;
            border: 1px solid transparent;
            box-shadow: none;
            color: alpha(@okp_light_text, 0.88);
            font-size: 12px;
        }

        button.okp-track-row:hover {
            background: rgba(0, 0, 0, 0.055);
            color: @okp_light_text;
        }

        button.okp-track-row:active {
            background: rgba(0, 0, 0, 0.09);
        }

        button.okp-track-row.is-selected {
            background: alpha(@okp_light_accent, 0.12);
            border-color: alpha(@okp_light_accent, 0.22);
            color: @okp_light_link;
        }

        button.okp-track-row.is-selected .okp-track-row-label {
            font-weight: 640;
        }

        button.okp-audio-track-row {
            min-height: 42px;
        }

        .okp-audio-track-name {
            color: inherit;
            font-size: 12px;
        }

        .okp-audio-track-detail {
            color: alpha(@okp_light_text, 0.54);
            font-size: 10.5px;
        }

        button.okp-audio-track-row.is-selected .okp-audio-track-name {
            font-weight: 640;
        }

        button.okp-track-row:disabled {
            background: transparent;
            border-color: transparent;
            color: alpha(@okp_light_text, 0.38);
        }

        button.okp-track-row:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.72);
        }

        .okp-track-check {
            min-width: 14px;
            min-height: 14px;
            color: @okp_light_link;
        }

        .okp-scribe-icon {
            color: alpha(@okp_light_link, 0.56);
        }

        popover.okp-command-popover.is-dark .okp-track-check {
            color: @okp_dark_link;
        }

        .okp-speed-popover button.okp-track-row {
            min-height: 30px;
            padding-left: 5px;
            padding-right: 5px;
        }

        button.okp-scribe-row {
            color: @okp_light_link;
        }

        button.okp-scribe-row:disabled {
            color: alpha(@okp_light_link, 0.54);
        }

        .okp-scribe-spinner {
            min-width: 16px;
            min-height: 16px;
            color: alpha(@okp_light_link, 0.72);
        }

        .okp-subtitle-action-icon {
            min-width: 16px;
            min-height: 16px;
        }

        .okp-subtitle-action-badge {
            min-height: 16px;
            padding: 0 5px;
            border-radius: 4px;
            background: rgba(0, 0, 0, 0.065);
            color: alpha(@okp_light_text, 0.52);
            font-size: 8.5px;
            font-weight: 720;
        }

        button.okp-scribe-row .okp-subtitle-action-badge {
            background: alpha(@okp_light_accent, 0.12);
            color: alpha(@okp_light_link, 0.64);
        }

        button.okp-online-subtitle-row:disabled {
            color: alpha(@okp_light_text, 0.38);
        }

        .okp-track-empty {
            min-height: 32px;
            margin: 0;
            padding: 5px 8px 5px 29px;
            border-radius: 4px;
            border: 1px solid transparent;
            background: transparent;
            color: alpha(@okp_light_text, 0.48);
            font-size: 12px;
        }

        .okp-track-divider {
            margin: 5px 4px;
            background: rgba(0, 0, 0, 0.11);
        }

        .okp-quick-delay-row {
            min-height: 34px;
            margin-top: 2px;
            padding: 2px 4px 0 7px;
        }

        .okp-quick-delay-label {
            color: alpha(@okp_light_text, 0.72);
            font-size: 12px;
        }

        .okp-quick-delay-value {
            color: @okp_light_link;
            font-size: 11.5px;
            font-weight: 650;
            font-feature-settings: 'tnum';
        }

        button.okp-quick-delay-button {
            min-width: 26px;
            min-height: 26px;
            padding: 0;
            border-radius: 4px;
            border: 1px solid transparent;
            background: transparent;
            box-shadow: none;
        }

        button.okp-quick-delay-button:hover {
            background: rgba(0, 0, 0, 0.06);
        }

        button.okp-quick-delay-button:focus-visible {
            outline: none;
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.72);
        }

        .okp-quick-style-row {
            min-height: 34px;
            padding: 2px 4px 2px 7px;
        }

        .okp-subtitle-preset-status {
            margin: 2px 7px 0;
            color: alpha(@okp_light_text, 0.56);
            font-size: 10.5px;
            line-height: 1.25;
        }

        button.okp-quick-style-button {
            min-height: 26px;
            padding: 2px 8px;
            border-radius: 5px;
            border: 1px solid transparent;
            background: rgba(0, 0, 0, 0.055);
            box-shadow: none;
            color: alpha(@okp_light_text, 0.86);
            font-size: 11.5px;
            font-weight: 600;
        }

        button.okp-quick-style-button:hover {
            background: rgba(0, 0, 0, 0.09);
        }

        button.okp-quick-style-button:disabled {
            background: rgba(0, 0, 0, 0.035);
            color: alpha(@okp_light_text, 0.48);
        }

        .okp-quick-preference-footer {
            margin: 4px -8px -8px;
            padding: 8px 14px;
            border-top: 1px solid rgba(0, 0, 0, 0.08);
            color: alpha(@okp_light_text, 0.48);
            font-size: 10.5px;
        }

        .okp-settings-audio-delay-row {
            margin: 0;
            padding: 10px 0;
            border-top: 1px solid rgba(0, 0, 0, 0.08);
        }

        .okp-settings-audio-delay-row .okp-sub-adjust-label {
            color: alpha(@okp_light_text, 0.72);
            font-size: 12px;
        }

        .okp-settings-audio-delay-row entry.okp-sub-adjust-entry {
            min-width: 74px;
            min-height: 28px;
            padding: 4px 7px;
            border-radius: 6px;
            border: 1px solid rgba(0, 0, 0, 0.16);
            background: @okp_light_surface;
            color: @okp_light_text;
            font-feature-settings: 'tnum';
        }

        .okp-settings-audio-delay-row entry.okp-sub-adjust-entry:focus {
            border-color: alpha(@okp_light_focus, 0.72);
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.14);
        }

        .okp-settings-audio-delay-row entry.okp-sub-adjust-entry.is-error {
            border-color: alpha(@okp_light_danger, 0.88);
            box-shadow: 0 0 0 2px alpha(@okp_light_danger, 0.14);
        }

        .okp-settings-audio-delay-row .okp-sub-adjust-unit {
            color: alpha(@okp_light_text, 0.58);
            font-size: 12px;
        }

        .okp-settings-audio-delay-row .okp-sub-adjust-button {
            min-width: 44px;
            min-height: 28px;
            padding: 4px 7px;
            border-radius: 6px;
            border: 1px solid rgba(0, 0, 0, 0.10);
            background: rgba(0, 0, 0, 0.035);
            color: alpha(@okp_light_text, 0.86);
        }

        .okp-settings-audio-delay-row .okp-sub-adjust-button:hover {
            background: rgba(0, 0, 0, 0.07);
        }

        window.okp-companion-window,
        window.okp-companion-window > contents {
            background: transparent;
            border: none;
            border-radius: 0;
        }

        .okp-companion-resize-zone {
            background: transparent;
        }

        .okp-media-info-card {
            background: @okp_light_canvas;
            color: @okp_light_text;
            border: none;
            border-radius: 0;
            box-shadow: none;
        }

        .okp-media-info-header {
            padding: 17px 20px 15px;
            border-bottom: 1px solid rgba(0, 0, 0, 0.07);
        }

        .okp-media-info-identity {
            min-width: 38px;
            min-height: 38px;
            border-radius: 9px;
            background: linear-gradient(150deg, @okp_light_accent, @okp_light_accent_hover);
            box-shadow: 0 4px 12px alpha(@okp_light_accent, 0.30);
            color: @okp_light_on_accent;
        }

        .okp-media-info-title {
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 17px;
            font-weight: 600;
        }

        .okp-media-info-subtitle,
        .okp-media-info-path {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 12px;
            font-weight: 400;
        }

        button.okp-media-info-close {
            min-width: 30px;
            min-height: 30px;
            padding: 0;
            border: none;
            border-radius: 7px;
            background: rgba(0, 0, 0, 0.04);
            box-shadow: none;
            color: rgba(0, 0, 0, 0.55);
        }

        button.okp-media-info-close:hover {
            background: rgba(0, 0, 0, 0.08);
            color: rgba(0, 0, 0, 0.75);
        }

        .okp-media-info-tabs {
            padding: 13px 20px 0;
        }

        .okp-media-info-tab-strip {
            padding: 3px;
            border-radius: 8px;
            background: rgba(0, 0, 0, 0.05);
        }

        button.okp-media-info-tab {
            min-width: 137px;
            min-height: 30px;
            padding: 0 8px;
            border: none;
            border-radius: 6px;
            background: transparent;
            box-shadow: none;
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 500;
        }

        button.okp-media-info-tab.is-active {
            background: @okp_light_surface;
            box-shadow: 0 1px 3px rgba(0, 0, 0, 0.10);
            color: @okp_light_link;
            font-weight: 600;
        }

        button.okp-media-info-tab:hover:not(.is-active) {
            background: rgba(255, 255, 255, 0.45);
            color: rgba(0, 0, 0, 0.68);
        }

        .okp-media-info-stack,
        .okp-media-info-scroller,
        .okp-media-info-scroller > viewport {
            background: @okp_light_canvas;
        }

        .okp-media-info-content {
            padding: 16px 20px 20px;
        }

        .okp-media-info-card .okp-media-info-grid {
            background: transparent;
        }

        .okp-media-info-scroller scrollbar {
            background: transparent;
            border: none;
        }

        .okp-media-info-scroller scrollbar trough {
            background: transparent;
            border: none;
        }

        .okp-media-info-scroller scrollbar slider {
            min-width: 4px;
            border-radius: 999px;
            background: rgba(0, 0, 0, 0.22);
        }

        .okp-media-info-card .okp-info-section {
            padding: 13px 16px;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
        }

        .okp-media-info-card .okp-info-section-title {
            margin-bottom: 11px;
            color: @okp_light_link;
            font-size: 11px;
            font-weight: 600;
        }

        .okp-media-info-card .okp-info-row {
            min-height: 18px;
        }

        .okp-media-info-card .okp-info-label {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 400;
        }

        .okp-media-info-card .okp-info-value {
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 500;
            font-feature-settings: 'tnum';
        }

        .okp-media-info-card .okp-info-row.is-highlight .okp-info-value {
            color: @okp_light_link;
            font-weight: 600;
        }

        .okp-media-info-card .okp-info-track-row {
            min-height: 42px;
            padding: 9px 11px;
            border-radius: 7px;
            background: transparent;
            border: 1px solid transparent;
        }

        .okp-media-info-card .okp-info-track-row.is-selected {
            background: alpha(@okp_light_accent, 0.07);
            border-color: alpha(@okp_light_accent, 0.16);
        }

        .okp-media-info-card .okp-info-track-kind {
            min-width: 34px;
            color: rgba(0, 0, 0, 0.40);
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 10px;
            font-weight: 500;
        }

        .okp-media-info-card .okp-info-track-current {
            background: alpha(@okp_light_accent, 0.14);
            color: @okp_light_link;
            font-size: 9px;
        }

        .okp-media-info-empty {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
        }

        .okp-media-info-footer {
            padding: 12px 20px;
            border-top: 1px solid rgba(0, 0, 0, 0.07);
        }

        .okp-media-info-path {
            color: rgba(0, 0, 0, 0.40);
            font-size: 11px;
        }

        button.okp-media-info-copy,
        button.okp-media-info-done {
            min-height: 32px;
            padding: 0 14px;
            border-radius: 7px;
            box-shadow: none;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        button.okp-media-info-copy {
            border: 1px solid rgba(0, 0, 0, 0.08);
            background: rgba(0, 0, 0, 0.05);
            color: @okp_light_text;
        }

        button.okp-media-info-copy:hover {
            background: rgba(0, 0, 0, 0.08);
        }

        button.okp-media-info-done {
            min-width: 70px;
            padding: 0 18px;
            border: none;
            background: @okp_light_accent;
            color: @okp_light_on_accent;
            box-shadow: 0 3px 10px alpha(@okp_light_accent, 0.28);
        }

        button.okp-media-info-done:hover {
            background: @okp_light_accent_hover;
        }

        button.okp-media-info-close:focus-visible,
        button.okp-media-info-tab:focus-visible,
        button.okp-media-info-copy:focus-visible,
        button.okp-media-info-done:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.42);
        }

        window.okp-media-info-window.is-dark .okp-media-info-card,
        window.okp-media-info-window.is-dark .okp-media-info-stack,
        window.okp-media-info-window.is-dark .okp-media-info-scroller,
        window.okp-media-info-window.is-dark .okp-media-info-scroller > viewport {
            background: @okp_dark_surface;
            color: rgba(255, 255, 255, 0.94);
        }

        window.okp-media-info-window.is-dark .okp-media-info-header,
        window.okp-media-info-window.is-dark .okp-media-info-footer {
            border-color: rgba(255, 255, 255, 0.08);
        }

        window.okp-media-info-window.is-dark .okp-media-info-title,
        window.okp-media-info-window.is-dark .okp-info-value,
        window.okp-media-info-window.is-dark button.okp-media-info-copy {
            color: rgba(255, 255, 255, 0.94);
        }

        window.okp-media-info-window.is-dark .okp-media-info-subtitle,
        window.okp-media-info-window.is-dark .okp-media-info-path,
        window.okp-media-info-window.is-dark .okp-info-label,
        window.okp-media-info-window.is-dark .okp-info-track-kind,
        window.okp-media-info-window.is-dark .okp-media-info-empty {
            color: rgba(255, 255, 255, 0.56);
        }

        window.okp-media-info-window.is-dark .okp-media-info-tab-strip,
        window.okp-media-info-window.is-dark button.okp-media-info-close,
        window.okp-media-info-window.is-dark button.okp-media-info-copy {
            background: rgba(255, 255, 255, 0.07);
            border-color: rgba(255, 255, 255, 0.08);
        }

        window.okp-media-info-window.is-dark button.okp-media-info-tab {
            color: rgba(255, 255, 255, 0.58);
        }

        window.okp-media-info-window.is-dark button.okp-media-info-tab.is-active,
        window.okp-media-info-window.is-dark .okp-info-section {
            background: rgba(255, 255, 255, 0.07);
            border-color: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.94);
        }

        window.okp-media-info-window.is-dark button.okp-media-info-tab.is-active,
        window.okp-media-info-window.is-dark .okp-info-section-title,
        window.okp-media-info-window.is-dark .okp-info-row.is-highlight .okp-info-value,
        window.okp-media-info-window.is-dark .okp-info-track-current {
            color: @okp_dark_link;
        }

        window.okp-media-info-window.is-dark .okp-media-info-scroller scrollbar slider {
            background: rgba(255, 255, 255, 0.24);
        }

        window.okp-media-info-window.is-high-contrast .okp-media-info-card,
        window.okp-media-info-window.is-high-contrast .okp-media-info-stack,
        window.okp-media-info-window.is-high-contrast .okp-media-info-scroller,
        window.okp-media-info-window.is-high-contrast .okp-media-info-scroller > viewport,
        window.okp-media-info-window.is-high-contrast .okp-info-section {
            background: #000000;
            border-color: #ffffff;
            color: #ffffff;
        }

        window.okp-media-info-window.is-high-contrast .okp-media-info-title,
        window.okp-media-info-window.is-high-contrast .okp-media-info-subtitle,
        window.okp-media-info-window.is-high-contrast .okp-media-info-path,
        window.okp-media-info-window.is-high-contrast .okp-info-label,
        window.okp-media-info-window.is-high-contrast .okp-info-value,
        window.okp-media-info-window.is-high-contrast .okp-info-section-title,
        window.okp-media-info-window.is-high-contrast .okp-info-track-kind,
        window.okp-media-info-window.is-high-contrast .okp-media-info-empty,
        window.okp-media-info-window.is-high-contrast button.okp-media-info-tab,
        window.okp-media-info-window.is-high-contrast button.okp-media-info-copy,
        window.okp-media-info-window.is-high-contrast button.okp-media-info-close {
            color: #ffffff;
        }

        window.okp-command-dialog {
            background: @okp_dark_surface;
            color: rgba(255, 255, 255, 0.9);
            border-radius: 0;
        }

        window.okp-command-dialog > contents {
            background: @okp_dark_surface;
        }

        .okp-command-dialog-title {
            color: rgba(255, 255, 255, 0.96);
            font-size: 16px;
            font-weight: 700;
        }

        window.okp-command-dialog entry {
            min-height: 34px;
            border-radius: 7px;
            border: 1px solid alpha(@okp_dark_accent, 0.42);
            background: rgba(255, 255, 255, 0.055);
            color: rgba(255, 255, 255, 0.92);
            box-shadow: none;
        }

        window.okp-command-dialog button {
            min-width: 72px;
            min-height: 34px;
            padding: 0 14px;
            border-radius: 7px;
            border: 1px solid rgba(255, 255, 255, 0.12);
            background: rgba(255, 255, 255, 0.08);
            color: rgba(255, 255, 255, 0.9);
            box-shadow: none;
        }

        window.okp-command-dialog button:hover {
            background: rgba(255, 255, 255, 0.13);
            color: rgba(255, 255, 255, 0.98);
        }

        window.okp-command-dialog button:active {
            background: alpha(@okp_dark_accent, 0.28);
            border-color: alpha(@okp_dark_accent, 0.48);
        }

        window.okp-command-dialog .okp-info-label {
            color: rgba(255, 255, 255, 0.62);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 500;
        }

        /* Missing-tooling hint (e.g. the YouTube resolver is not installed): a warm,
           attention-drawing tint that stays calm — the state is informational, not an error. */
        window.okp-command-dialog .okp-info-label.okp-info-label-muted {
            color: @okp_dark_warning;
        }

        /* Export Clip: a range the session refuses, and the job's outcome banner. */
        window.okp-command-dialog .okp-info-label.okp-clip-export-error {
            color: @okp_dark_danger;
        }

        window.okp-clip-export-dialog .okp-clip-export-banner {
            padding: 8px 10px;
            border-radius: 7px;
            border: 1px solid rgba(255, 255, 255, 0.12);
        }

        window.okp-clip-export-dialog .okp-clip-export-banner.okp-clip-export-banner-danger {
            background: alpha(@okp_dark_danger, 0.11);
            border-color: alpha(@okp_dark_danger, 0.35);
        }

        window.okp-clip-export-dialog .okp-clip-export-banner.okp-clip-export-banner-warning {
            background: alpha(@okp_dark_warning, 0.11);
            border-color: alpha(@okp_dark_warning, 0.35);
        }

        window.okp-clip-export-dialog .okp-clip-export-banner.okp-clip-export-banner-accent {
            background: alpha(@okp_dark_accent, 0.11);
            border-color: alpha(@okp_dark_accent, 0.35);
        }

        .okp-clip-export-banner-title {
            color: rgba(255, 255, 255, 0.96);
            font-weight: 700;
        }

        window.okp-clip-export-dialog button.suggested-action {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-settings-window {
            background: transparent;
        }

        window.okp-settings-window > contents {
            background: transparent;
            box-shadow: none;
            border: none;
        }

        window.okp-settings-window headerbar,
        window.okp-settings-window decoration {
            min-height: 0;
            margin: 0;
            padding: 0;
            border: none;
            background: transparent;
            box-shadow: none;
        }

        .okp-settings-root {
            background: @okp_light_canvas;
            color: @okp_light_text;
            border: none;
            border-radius: 0;
        }

        window.okp-settings-window {
            background: @okp_light_canvas;
        }

        .okp-settings-titlebar {
            min-height: 41px;
            padding: 0 144px 0 16px;
            background: @okp_light_canvas;
            border-bottom: 1px solid rgba(0, 0, 0, 0.05);
        }

        .okp-settings-titlebar-label {
            color: rgba(0, 0, 0, 0.70);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 600;
        }

        .okp-settings-body {
            background: @okp_light_canvas;
        }

        .okp-settings-rail-frame {
            background: rgba(0, 0, 0, 0.015);
        }

        .okp-settings-rail {
            padding: 12px 10px 0;
            background: rgba(0, 0, 0, 0.015);
            border-right: 1px solid rgba(0, 0, 0, 0.05);
        }

        entry.okp-settings-search {
            min-height: 16px;
            margin-bottom: 6px;
            padding: 7px 10px;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid @okp_light_border_subtle;
            box-shadow: none;
            color: @okp_light_text;
            font-size: 12.5px;
            font-weight: 400;
        }

        entry.okp-settings-search:focus,
        entry.okp-settings-search:focus-within {
            border-color: alpha(@okp_light_focus, 0.78);
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.16);
        }

        /* The Windows rail states the distance from the magnifier to the query outright:
           SettingsWindow.xaml lays the icon and the text out in a horizontal StackPanel
           whose spacing is 8. GTK leaves 6, which reads as no gap at all beside a 16px
           glyph, so the remaining 2 is added here.

           It is added to the text rather than to the icon because GtkImage keeps its
           request square: a horizontal margin on the icon is charged to the entry's height
           as well, which measures 32px tall untouched, 34px with 2px on the icon and 40px
           with 8px. GtkText has no such coupling, so this moves the gap and nothing else. */
        entry.okp-settings-search > text {
            padding-left: 2px;
        }

        button.okp-settings-search-result {
            min-height: 40px;
            margin: -2px 0 5px;
            padding: 6px 10px;
            border: none;
            border-radius: 7px;
            background: alpha(@okp_light_accent, 0.08);
            box-shadow: inset 2px 0 0 alpha(@okp_light_accent, 0.65);
            color: @okp_light_text;
        }

        button.okp-settings-search-result:hover {
            background: alpha(@okp_light_accent, 0.13);
        }

        .okp-settings-search-result-label {
            color: inherit;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11.5px;
            font-weight: 600;
        }

        .okp-settings-search-result-page {
            color: rgba(0, 0, 0, 0.45);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 10.5px;
            font-weight: 400;
        }

        entry.okp-shortcuts-search {
            min-height: 30px;
            margin-bottom: 2px;
            padding: 6px 10px;
            border-radius: 7px;
            background: @okp_light_surface;
            border: 1px solid @okp_light_border_subtle;
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
        }

        entry.okp-shortcuts-search:focus {
            border-color: alpha(@okp_light_focus, 0.68);
            box-shadow: 0 0 0 1px alpha(@okp_light_focus, 0.18);
        }

        .okp-settings-nav-row {
            min-height: 18px;
            padding: 8px 10px;
            border: none;
            border-radius: 7px;
            background: transparent;
            box-shadow: none;
            color: rgba(0, 0, 0, 0.72);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 400;
        }

        .okp-settings-nav-row:hover {
            background: rgba(0, 0, 0, 0.035);
        }

        .okp-settings-nav-row.is-selected {
            background: alpha(@okp_light_accent, 0.13);
            box-shadow: none;
            border-radius: 10px;
            color: @okp_light_link;
            font-weight: 600;
        }

        .okp-settings-nav-icon {
            min-width: 16px;
            min-height: 16px;
            color: inherit;
        }

        .okp-settings-footer-rule {
            background: rgba(0, 0, 0, 0.07);
        }

        .okp-captionless-window-drag-layer {
            min-height: 42px;
            background: transparent;
        }

        .okp-settings-window-controls {
            min-height: 42px;
        }

        .okp-settings-window-control {
            min-width: 48px;
            min-height: 42px;
            padding: 0;
            border: none;
            border-radius: 0;
            background: transparent;
            box-shadow: none;
            color: @okp_light_text;
        }

        .okp-settings-window-control:hover {
            background: rgba(0, 0, 0, 0.06);
        }

        .okp-settings-window-control-glyph {
            min-width: 10px;
            min-height: 10px;
            color: @okp_light_text;
        }

        button.okp-settings-window-control:hover .okp-settings-window-control-glyph {
            color: @okp_light_text;
        }

        button.okp-settings-window-close:hover {
            background: @okp_danger_fill;
        }

        button.okp-settings-window-close:hover .okp-settings-window-control-glyph {
            color: #ffffff;
        }

        .okp-settings-stack {
            background: @okp_light_canvas;
        }

        .okp-settings-scroller {
            background: @okp_light_canvas;
        }

        .okp-settings-page {
            padding: 24px 28px 28px 28px;
        }

        .okp-settings-content {
            padding-right: 4px;
        }

        .okp-about-pane {
            padding: 24px 28px 0 28px;
            background: @okp_light_canvas;
        }

        .okp-about-identity {
            min-height: 94px;
        }

        .okp-about-illustration {
            min-width: 118px;
            min-height: 94px;
        }

        .okp-about-illustration-art {
            color: @okp_light_accent;
        }

        .okp-about-wordmark {
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 30px;
            letter-spacing: 0;
        }

        .okp-about-wordmark-ok {
            font-weight: 700;
        }

        .okp-about-wordmark-player {
            font-weight: 300;
        }

        .okp-about-chip-row {
            margin-top: 10px;
        }

        .okp-about-version-chip {
            padding: 3px 9px;
            border-radius: 6px;
            background: @okp_light_surface_raised;
            color: @okp_light_text;
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 11.5px;
            font-weight: 600;
            font-feature-settings: 'tnum';
        }

        .okp-about-channel-chip {
            padding: 4px 9px;
            border-radius: 6px;
            background: alpha(@okp_light_accent, 0.12);
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 10px;
            font-weight: 600;
            letter-spacing: 0;
            text-transform: uppercase;
        }

        .okp-about-tagline {
            margin-top: 11px;
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 13px;
            font-weight: 400;
        }

        .okp-about-byline {
            margin-top: 3px;
            color: rgba(0, 0, 0, 0.40);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11.5px;
            font-weight: 400;
        }

        .okp-about-identity-divider {
            margin: 22px 0;
            background: rgba(0, 0, 0, 0.07);
        }

        .okp-about-card {
            padding: 14px 16px;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
        }

        .okp-about-card-title {
            margin-bottom: 13px;
            color: rgba(0, 0, 0, 0.40);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .okp-about-row {
            min-height: 14px;
        }

        .okp-about-row-label {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 400;
        }

        .okp-about-row-detail {
            color: rgba(0, 0, 0, 0.40);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11.5px;
            font-weight: 400;
        }

        .okp-about-row-value,
        .okp-about-row-value-mono {
            color: @okp_light_text;
            font-size: 12.5px;
            font-weight: 500;
        }

        .okp-about-row-value {
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
        }

        .okp-about-row-value-mono {
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 12px;
            font-feature-settings: 'tnum';
        }

        .okp-about-host-grid {
            min-width: 0;
        }

        .okp-about-tag {
            padding: 2px 6px;
            border-radius: 5px;
            background: rgba(0, 0, 0, 0.05);
            color: rgba(0, 0, 0, 0.40);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 8.5px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .okp-about-tag.is-accent {
            background: alpha(@okp_light_accent, 0.12);
            color: @okp_light_link;
        }

        .okp-about-copy-button {
            min-height: 34px;
            padding: 0 14px;
            border-radius: 7px;
            background: @okp_light_surface_raised;
            border: 1px solid rgba(0, 0, 0, 0.06);
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        .okp-about-copy-button:hover {
            background: shade(@okp_light_surface_raised, 0.96);
        }

        .okp-about-check-button {
            min-width: 132px;
            min-height: 34px;
            padding: 0 14px;
            border-radius: 7px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 400;
        }

        .okp-about-check-button:hover {
            background: @okp_light_surface_raised;
        }

        button.okp-settings-switch {
            min-width: 39px;
            min-height: 22px;
            padding: 3px;
            border: none;
            border-radius: 999px;
            background: @okp_light_border_subtle;
            box-shadow: none;
        }

        button.okp-settings-switch.is-active {
            background: @okp_light_accent;
        }

        button.okp-settings-switch:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.35);
        }

        .okp-settings-switch-knob {
            min-width: 16px;
            min-height: 16px;
            border-radius: 999px;
            background: #ffffff;
        }

        .okp-about-link-button {
            min-height: 24px;
            padding: 0;
            border: none;
            background: transparent;
            box-shadow: none;
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        .okp-about-link-arrow {
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        .okp-about-link-dot {
            min-width: 3px;
            min-height: 24px;
            color: rgba(0, 0, 0, 0.40);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 8px;
            font-weight: 600;
        }

        .okp-update-status {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
        }

        .okp-mpv-conf-scroller {
            min-height: 132px;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
        }

        textview.okp-mpv-conf-editor,
        textview.okp-mpv-conf-editor text {
            padding: 10px;
            background: @okp_light_surface;
            color: @okp_light_text;
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 12px;
            font-weight: 500;
            caret-color: @okp_light_accent;
        }

        textview.okp-mpv-conf-editor selection,
        textview.okp-mpv-conf-editor text selection {
            background: alpha(@okp_light_accent, 0.24);
            color: @okp_light_text;
        }

        /* Switch rows sit inside an .okp-info-section card, so they use the same
           recessed inset as the track rows instead of a second white card with a
           matching border. That keeps grouped settings from reading as
           card-inside-card clutter. */
        .okp-settings-switch-row {
            min-height: 44px;
            padding: 8px 2px;
            border-radius: 0;
            background: transparent;
            border: none;
            border-bottom: 1px solid alpha(@okp_light_border_subtle, 0.72);
        }

        .okp-settings-state-pill {
            min-width: 34px;
            padding: 3px 8px;
            border-radius: 999px;
            background: alpha(@okp_light_accent, 0.12);
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11px;
            font-weight: 600;
        }

        .okp-integration-state-pill {
            min-width: 74px;
            padding: 4px 8px;
            border-radius: 999px;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11px;
            font-weight: 600;
        }

        .okp-integration-state-pill.is-good {
            background: alpha(@okp_light_success, 0.12);
            color: @okp_light_success;
        }

        .okp-integration-state-pill.is-warning {
            background: alpha(@okp_light_warning, 0.14);
            color: @okp_light_warning;
        }

        .okp-integration-state-pill.is-bad {
            background: alpha(@okp_light_danger, 0.12);
            color: @okp_light_danger;
        }

        .okp-info-section {
            padding: 14px 16px;
            border-radius: 8px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
        }

        .okp-info-section-title {
            margin-bottom: 10px;
            color: rgba(0, 0, 0, 0.40);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .okp-info-row {
            min-height: 22px;
        }

        .okp-info-label {
            color: rgba(0, 0, 0, 0.50);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 400;
        }

        .okp-info-value {
            color: @okp_light_text;
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 12px;
            font-weight: 500;
            font-feature-settings: 'tnum';
        }

        .okp-info-row.is-highlight .okp-info-value {
            color: @okp_light_link;
            font-weight: 700;
        }

        .okp-settings-row {
            min-height: 34px;
        }

        .okp-settings-action-row {
            margin-top: 8px;
        }

        .okp-settings-hint {
            margin-top: 6px;
            color: rgba(0, 0, 0, 0.46);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11.5px;
            font-weight: 400;
        }

        .okp-shortcuts-list {
            margin-top: 4px;
        }

        .okp-shortcut-row {
            min-height: 44px;
            padding: 7px 0;
            border-bottom: 1px solid rgba(0, 0, 0, 0.06);
        }

        .okp-shortcut-row:last-child {
            border-bottom: none;
        }

        .okp-shortcut-row.is-conflict {
            color: @okp_light_danger;
        }

        .okp-shortcut-action-title {
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 500;
        }

        .okp-shortcut-action-id {
            color: rgba(0, 0, 0, 0.40);
            font-family: 'JetBrains Mono', 'Cascadia Mono', monospace;
            font-size: 10.5px;
            font-feature-settings: 'tnum';
        }

        .okp-shortcut-badge {
            padding: 2px 6px;
            border-radius: 5px;
            background: alpha(@okp_light_accent, 0.12);
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 8.5px;
            font-weight: 600;
        }

        button.okp-shortcut-chip {
            min-width: 82px;
            min-height: 30px;
            padding: 0 10px;
            border-radius: 7px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.07);
            box-shadow: none;
            color: @okp_light_text;
        }

        button.okp-shortcut-chip:hover {
            background: @okp_light_surface_raised;
        }

        button.okp-shortcut-chip.is-secondary {
            min-width: 66px;
        }

        button.okp-shortcut-chip.is-empty {
            background: transparent;
            border-color: alpha(@okp_light_accent, 0.18);
            color: @okp_light_link;
        }

        button.okp-shortcut-chip.is-empty:hover {
            background: alpha(@okp_light_accent, 0.08);
        }

        button.okp-shortcut-chip.is-capturing {
            background: alpha(@okp_light_accent, 0.12);
            border-color: alpha(@okp_light_accent, 0.52);
        }

        button.okp-shortcut-chip.is-conflict {
            background: alpha(@okp_light_danger, 0.10);
            border-color: alpha(@okp_light_danger, 0.42);
        }

        .okp-shortcut-chip-label {
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11.5px;
            font-weight: 600;
            font-feature-settings: 'tnum';
        }

        button.okp-shortcut-reset {
            min-width: 52px;
            min-height: 30px;
            padding: 0 10px;
            border-radius: 7px;
            background: transparent;
            border: 1px solid transparent;
            box-shadow: none;
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        button.okp-shortcut-reset:hover {
            background: alpha(@okp_light_accent, 0.08);
        }

        button.okp-shortcut-reset:disabled {
            color: rgba(0, 0, 0, 0.24);
        }

        .okp-settings-scale trough {
            min-height: 6px;
            border-radius: 999px;
            background: rgba(0, 0, 0, 0.13);
        }

        .okp-settings-scale highlight {
            min-height: 6px;
            border-radius: 999px;
            background: @okp_light_accent;
        }

        .okp-settings-scale slider {
            min-width: 18px;
            min-height: 18px;
            border-radius: 999px;
            background: #ffffff;
            border: 1px solid rgba(0, 0, 0, 0.13);
        }

        .okp-settings-button {
            min-width: 82px;
            min-height: 32px;
            border-radius: 7px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
        }

        .okp-settings-button:hover {
            background: @okp_light_surface_raised;
        }

        dropdown.okp-history-retention button {
            min-width: 132px;
            min-height: 32px;
            padding: 0 10px;
            border-radius: 7px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.06);
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
        }

        dropdown.okp-history-retention button:hover {
            background: @okp_light_surface_raised;
        }

        button.okp-screenshot-format-button {
            min-width: 62px;
        }

        button.okp-screenshot-format-button.is-selected {
            background: alpha(@okp_light_accent, 0.12);
            border-color: alpha(@okp_light_accent, 0.38);
            color: @okp_light_link;
            font-weight: 650;
        }

        .okp-settings-button:disabled,
        .okp-settings-stepper-button:disabled {
            background: @okp_light_canvas;
            border-color: rgba(0, 0, 0, 0.04);
            color: rgba(0, 0, 0, 0.32);
        }

        button.okp-settings-stepper-button {
            min-width: 58px;
            padding: 0 10px;
            font-feature-settings: 'tnum';
        }

        .okp-empty-state {
            min-height: 40px;
            margin: 2px 0;
            padding: 14px;
            border-radius: 8px;
            background: @okp_light_canvas;
            border: 1px dashed rgba(0, 0, 0, 0.13);
        }

        .okp-empty-state-icon {
            color: rgba(0, 0, 0, 0.34);
            -gtk-icon-size: 14px;
        }

        .okp-empty-state-text {
            color: rgba(0, 0, 0, 0.46);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 400;
        }

        button.okp-settings-track-row {
            min-height: 34px;
            padding: 7px 10px;
            border-radius: 7px;
            background: @okp_light_surface;
            border: 1px solid rgba(0, 0, 0, 0.04);
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 400;
        }

        button.okp-settings-track-row:hover {
            background: @okp_light_surface_raised;
        }

        button.okp-settings-track-row.is-selected {
            background: alpha(@okp_light_accent, 0.12);
            border-color: alpha(@okp_light_accent, 0.24);
            color: @okp_light_link;
            font-weight: 600;
        }

        .okp-info-track-row {
            min-height: 44px;
            padding: 8px 9px;
            border-radius: 7px;
            background: @okp_light_canvas;
            border: 1px solid rgba(0, 0, 0, 0.04);
        }

        .okp-info-track-row.is-selected {
            background: alpha(@okp_light_accent, 0.10);
            border-color: alpha(@okp_light_accent, 0.18);
        }

        .okp-info-track-kind {
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .okp-info-track-title {
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12.5px;
            font-weight: 600;
        }

        .okp-info-track-current {
            padding: 2px 6px;
            border-radius: 5px;
            background: alpha(@okp_light_accent, 0.12);
            color: @okp_light_link;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 8.5px;
            font-weight: 600;
            letter-spacing: 0;
        }

        .okp-info-track-detail {
            color: rgba(0, 0, 0, 0.48);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 11.5px;
        }

        .okp-info-footer-button {
            min-width: 82px;
            min-height: 34px;
            padding: 0 14px;
            border-radius: 7px;
            background: @okp_light_surface_raised;
            border: 1px solid rgba(0, 0, 0, 0.06);
            box-shadow: none;
            color: @okp_light_text;
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        .okp-info-footer-button:hover {
            background: shade(@okp_light_surface_raised, 0.96);
        }

        .okp-settings-segmented {
            padding: 3px;
            border-radius: 8px;
            background: rgba(0, 0, 0, 0.055);
        }

        button.okp-settings-segment-button {
            min-width: 72px;
            min-height: 30px;
            padding: 0 10px;
            border: none;
            border-radius: 6px;
            background: transparent;
            box-shadow: none;
            color: rgba(0, 0, 0, 0.54);
            font-family: 'Noto Sans', 'Inter', 'Cantarell', sans-serif;
            font-size: 12px;
            font-weight: 600;
        }

        button.okp-settings-segment-button:hover {
            background: rgba(255, 255, 255, 0.52);
        }

        button.okp-settings-segment-button.is-selected {
            background: @okp_light_surface;
            color: @okp_light_text;
            box-shadow: 0 1px 3px rgba(0, 0, 0, 0.12);
        }

        button.okp-settings-segment-button.okp-subtitle-style-choice {
            min-width: 52px;
            padding: 0 6px;
            font-size: 11.5px;
        }

        window.okp-settings-window.is-dark,
        window.okp-settings-window.is-dark .okp-settings-root,
        window.okp-settings-window.is-dark .okp-settings-titlebar,
        window.okp-settings-window.is-dark .okp-settings-body,
        window.okp-settings-window.is-dark .okp-settings-stack,
        window.okp-settings-window.is-dark .okp-settings-scroller,
        window.okp-settings-window.is-dark .okp-settings-page,
        window.okp-settings-window.is-dark .okp-about-pane {
            background: @okp_dark_canvas;
            color: rgba(255, 255, 255, 0.94);
        }

        window.okp-settings-window.is-dark .okp-settings-titlebar {
            border-bottom-color: rgba(255, 255, 255, 0.06);
        }

        window.okp-settings-window.is-dark .okp-settings-titlebar-label {
            color: rgba(255, 255, 255, 0.74);
        }

        window.okp-settings-window.is-dark .okp-settings-rail-frame,
        window.okp-settings-window.is-dark .okp-settings-rail {
            background: rgba(255, 255, 255, 0.02);
        }

        window.okp-settings-window.is-dark .okp-settings-rail {
            border-right-color: rgba(255, 255, 255, 0.06);
        }

        window.okp-settings-window.is-dark entry.okp-settings-search,
        window.okp-settings-window.is-dark entry.okp-shortcuts-search {
            background: rgba(255, 255, 255, 0.05);
            border-color: rgba(255, 255, 255, 0.09);
            color: rgba(255, 255, 255, 0.74);
        }

        window.okp-settings-window.is-dark button.okp-settings-search-result {
            background: alpha(@okp_dark_accent, 0.10);
            box-shadow: inset 2px 0 0 alpha(@okp_dark_accent, 0.70);
            color: rgba(255, 255, 255, 0.90);
        }

        window.okp-settings-window.is-dark button.okp-settings-search-result:hover {
            background: alpha(@okp_dark_accent, 0.16);
        }

        window.okp-settings-window.is-dark .okp-settings-search-result-page {
            color: rgba(255, 255, 255, 0.48);
        }

        window.okp-settings-window.is-dark .okp-settings-nav-row {
            color: rgba(255, 255, 255, 0.74);
        }

        window.okp-settings-window.is-dark .okp-settings-nav-row:hover {
            background: rgba(255, 255, 255, 0.05);
        }

        window.okp-settings-window.is-dark .okp-settings-nav-row.is-selected {
            background: alpha(@okp_dark_accent, 0.18);
            box-shadow: none;
            border-radius: 10px;
            color: @okp_dark_accent;
        }

        window.okp-settings-window.is-dark .okp-settings-footer-rule {
            background: rgba(255, 255, 255, 0.06);
        }

        window.okp-settings-window.is-dark .okp-settings-window-control,
        window.okp-settings-window.is-dark .okp-settings-window-control-glyph {
            color: rgba(255, 255, 255, 0.60);
        }

        window.okp-settings-window.is-dark .okp-settings-window-control:hover {
            background: rgba(255, 255, 255, 0.08);
        }

        window.okp-settings-window.is-dark button.okp-settings-window-close:hover {
            background: @okp_danger_fill;
        }

        window.okp-settings-window.is-dark button.okp-settings-window-control:hover .okp-settings-window-control-glyph {
            color: rgba(255, 255, 255, 0.96);
        }

        window.okp-settings-window.is-dark .okp-about-illustration-art {
            color: @okp_dark_link;
        }

        window.okp-settings-window.is-dark .okp-about-wordmark,
        window.okp-settings-window.is-dark .okp-about-row-value,
        window.okp-settings-window.is-dark .okp-about-row-value-mono,
        window.okp-settings-window.is-dark .okp-info-value,
        window.okp-settings-window.is-dark .okp-update-action-title,
        window.okp-settings-window.is-dark .okp-shortcut-action-title {
            color: rgba(255, 255, 255, 0.94);
        }

        window.okp-settings-window.is-dark .okp-about-tagline,
        window.okp-settings-window.is-dark .okp-about-row-label,
        window.okp-settings-window.is-dark .okp-info-label,
        window.okp-settings-window.is-dark .okp-update-status,
        window.okp-settings-window.is-dark .okp-update-setup-commands,
        window.okp-settings-window.is-dark .okp-update-action-detail,
        window.okp-settings-window.is-dark .okp-info-track-detail {
            color: rgba(255, 255, 255, 0.56);
        }

        window.okp-settings-window.is-dark .okp-settings-hint {
            color: rgba(255, 255, 255, 0.50);
        }

        window.okp-settings-window.is-dark .okp-about-byline,
        window.okp-settings-window.is-dark .okp-about-card-title,
        window.okp-settings-window.is-dark .okp-about-row-detail,
        window.okp-settings-window.is-dark .okp-shortcut-action-id,
        window.okp-settings-window.is-dark .okp-info-section-title {
            color: rgba(255, 255, 255, 0.42);
        }

        window.okp-settings-window.is-dark .okp-about-identity-divider {
            background: rgba(255, 255, 255, 0.08);
        }

        window.okp-settings-window.is-dark .okp-shortcut-row {
            border-color: rgba(255, 255, 255, 0.08);
        }

        window.okp-settings-window.is-dark .okp-about-card,
        window.okp-settings-window.is-dark .okp-info-section,
        window.okp-settings-window.is-dark .okp-update-action-surface {
            background: rgba(255, 255, 255, 0.035);
            border-color: rgba(255, 255, 255, 0.07);
        }

        window.okp-settings-window.is-dark .okp-about-version-chip,
        window.okp-settings-window.is-dark .okp-about-tag,
        window.okp-settings-window.is-dark .okp-about-copy-button {
            background: rgba(255, 255, 255, 0.07);
            border-color: rgba(255, 255, 255, 0.07);
            color: rgba(255, 255, 255, 0.94);
        }

        window.okp-settings-window.is-dark .okp-about-channel-chip,
        window.okp-settings-window.is-dark .okp-about-tag.is-accent,
        window.okp-settings-window.is-dark .okp-settings-state-pill,
        window.okp-settings-window.is-dark .okp-shortcut-badge,
        window.okp-settings-window.is-dark .okp-info-track-current {
            background: alpha(@okp_dark_accent, 0.16);
            color: @okp_dark_link;
        }

        window.okp-settings-window.is-dark .okp-about-link-button,
        window.okp-settings-window.is-dark .okp-about-link-arrow,
        window.okp-settings-window.is-dark button.okp-shortcut-reset,
        window.okp-settings-window.is-dark .okp-info-row.is-highlight .okp-info-value {
            color: @okp_dark_link;
        }

        window.okp-settings-window.is-dark .okp-about-link-dot {
            color: rgba(255, 255, 255, 0.42);
        }

        window.okp-settings-window.is-dark .okp-settings-switch-row {
            background: transparent;
            border: none;
            border-bottom: 1px solid alpha(@okp_dark_border_subtle, 0.65);
            color: @okp_dark_text;
        }

        window.okp-settings-window.is-dark button.okp-settings-track-row,
        window.okp-settings-window.is-dark .okp-info-track-row,
        window.okp-settings-window.is-dark button.okp-shortcut-chip,
        window.okp-settings-window.is-dark .okp-empty-state,
        window.okp-settings-window.is-dark .okp-mpv-conf-scroller,
        window.okp-settings-window.is-dark textview.okp-mpv-conf-editor,
        window.okp-settings-window.is-dark textview.okp-mpv-conf-editor text,
        window.okp-settings-window.is-dark .okp-settings-button,
        window.okp-settings-window.is-dark dropdown.okp-history-retention button {
            background: rgba(255, 255, 255, 0.05);
            border-color: rgba(255, 255, 255, 0.07);
            color: rgba(255, 255, 255, 0.90);
        }

        window.okp-settings-window.is-dark .okp-settings-button:hover,
        window.okp-settings-window.is-dark dropdown.okp-history-retention button:hover,
        window.okp-settings-window.is-dark button.okp-settings-track-row:hover,
        window.okp-settings-window.is-dark button.okp-shortcut-chip:hover,
        window.okp-settings-window.is-dark .okp-about-copy-button:hover {
            background: rgba(255, 255, 255, 0.09);
        }

        scale.okp-settings-scale highlight {
            background: @okp_light_accent;
        }

        window.okp-settings-window.is-dark scale.okp-settings-scale highlight,
        window.okp-settings-window.is-dark button.okp-settings-switch.is-active {
            background: @okp_dark_accent;
        }

        window.okp-settings-window.is-dark button.okp-settings-switch {
            background: rgba(255, 255, 255, 0.20);
        }

        window.okp-settings-window.is-dark button.okp-settings-switch:focus-visible {
            box-shadow: 0 0 0 2px alpha(@okp_dark_focus, 0.45);
        }

        window.okp-settings-window.is-dark .okp-settings-segmented {
            background: rgba(255, 255, 255, 0.06);
        }

        window.okp-settings-window.is-dark button.okp-settings-segment-button {
            color: rgba(255, 255, 255, 0.58);
        }

        window.okp-settings-window.is-dark button.okp-settings-segment-button:hover {
            background: rgba(255, 255, 255, 0.06);
        }

        window.okp-settings-window.is-dark button.okp-settings-segment-button.is-selected {
            background: rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.94);
            box-shadow: 0 1px 3px rgba(0, 0, 0, 0.35);
        }

        window.okp-settings-window.is-dark scrollbar,
        window.okp-settings-window.is-dark scrollbar trough {
            background: transparent;
            border: none;
        }

        window.okp-settings-window.is-dark scrollbar slider {
            background: rgba(255, 255, 255, 0.24);
        }

        window.okp-settings-window.is-high-contrast,
        window.okp-settings-window.is-high-contrast .okp-settings-root,
        window.okp-settings-window.is-high-contrast .okp-settings-titlebar,
        window.okp-settings-window.is-high-contrast .okp-settings-body,
        window.okp-settings-window.is-high-contrast .okp-settings-rail,
        window.okp-settings-window.is-high-contrast .okp-settings-stack,
        window.okp-settings-window.is-high-contrast .okp-settings-scroller,
        window.okp-settings-window.is-high-contrast .okp-settings-page,
        window.okp-settings-window.is-high-contrast .okp-about-pane {
            background: #000000;
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast .okp-about-card,
        window.okp-settings-window.is-high-contrast .okp-info-section,
        window.okp-settings-window.is-high-contrast .okp-settings-switch-row,
        window.okp-settings-window.is-high-contrast .okp-update-action-surface,
        window.okp-settings-window.is-high-contrast .okp-settings-button,
        window.okp-settings-window.is-high-contrast dropdown.okp-history-retention button {
            background: #000000;
            border-color: #ffffff;
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast .okp-settings-titlebar-label,
        window.okp-settings-window.is-high-contrast .okp-settings-nav-row,
        window.okp-settings-window.is-high-contrast .okp-settings-window-control,
        window.okp-settings-window.is-high-contrast .okp-settings-window-control-glyph,
        window.okp-settings-window.is-high-contrast .okp-about-wordmark,
        window.okp-settings-window.is-high-contrast .okp-about-tagline,
        window.okp-settings-window.is-high-contrast .okp-about-byline,
        window.okp-settings-window.is-high-contrast .okp-about-card-title,
        window.okp-settings-window.is-high-contrast .okp-about-row-label,
        window.okp-settings-window.is-high-contrast .okp-about-row-detail,
        window.okp-settings-window.is-high-contrast .okp-about-row-value,
        window.okp-settings-window.is-high-contrast .okp-about-row-value-mono,
        window.okp-settings-window.is-high-contrast .okp-about-link-button,
        window.okp-settings-window.is-high-contrast .okp-about-link-arrow,
        window.okp-settings-window.is-high-contrast .okp-info-label,
        window.okp-settings-window.is-high-contrast .okp-info-value,
        window.okp-settings-window.is-high-contrast .okp-update-status,
        window.okp-settings-window.is-high-contrast .okp-update-action-title,
        window.okp-settings-window.is-high-contrast .okp-update-setup-commands,
        window.okp-settings-window.is-high-contrast .okp-update-action-detail,
        window.okp-settings-window.is-high-contrast .okp-shortcut-action-title,
        window.okp-settings-window.is-high-contrast .okp-shortcut-action-id {
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast button.okp-update-primary-button {
            background: #ffffff;
            color: #000000;
            border: 1px solid #ffffff;
        }

        window.okp-settings-window.is-high-contrast .okp-settings-hint {
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast entry.okp-settings-search,
        window.okp-settings-window.is-high-contrast entry.okp-shortcuts-search,
        window.okp-settings-window.is-high-contrast button.okp-shortcut-chip,
        window.okp-settings-window.is-high-contrast textview.okp-mpv-conf-editor,
        window.okp-settings-window.is-high-contrast textview.okp-mpv-conf-editor text {
            background: #000000;
            border-color: #ffffff;
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast button.okp-settings-search-result {
            background: #000000;
            border: 1px solid #ffffff;
            box-shadow: none;
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast .okp-settings-search-result-page {
            color: #ffffff;
        }

        window.okp-settings-window.is-high-contrast .okp-settings-nav-row.is-selected,
        window.okp-settings-window.is-high-contrast button.okp-settings-segment-button.is-selected {
            background: #ffffff;
            color: #000000;
            box-shadow: none;
        }

        /* The shared Welcome/History rules above are written for the dark
           base. Where they name a theme-specific role (focus, link), the light
           theme takes its own; the dark theme gets readable emphasis in the
           rules written for the light base. */
        .is-light button.okp-recent-card:focus-visible {
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.58);
        }

        .is-light entry.okp-history-search:focus-within {
            border-color: alpha(@okp_light_focus, 0.75);
            box-shadow: 0 0 0 1px alpha(@okp_light_focus, 0.32);
        }

        .is-light button.okp-history-row:focus-visible {
            box-shadow: inset 0 0 0 1px alpha(@okp_light_focus, 0.62);
        }

        .is-light .okp-welcome-private-icon { color: alpha(@okp_light_link, 0.88); }
        .is-light .okp-history-row-progress-label { color: alpha(@okp_light_link, 0.86); }
        .is-light .okp-private-hero-icon { color: @okp_light_accent; }
        .is-dark .okp-idle-footer-status:not(.is-private) { color: @okp_dark_text_muted; }
        .is-dark .okp-history-progress-label,
        .is-dark .okp-history-state-icon-wrap { color: @okp_dark_link; }

        /* #731. A widget node that takes its icon from CSS is the one kind of
           chrome icon neither a call site nor a resource path can reach: GTK's
           own stylesheet names the standard icon, and an application provider
           outranks the theme, so naming the shipped icon here is what makes it
           ours. These are exactly the two selectors GTK's own stylesheet points
           at the icon theme for the widgets this shell uses - `dropdown arrow`
           and `spinner`. Arrow nodes GTK draws nothing for are left alone: an
           icon-source there would add an arrow rather than replace one. */
        dropdown arrow,
        combobox arrow {
            -gtk-icon-source: -gtk-icontheme('okp-pan-down-symbolic');
        }

        spinner {
            -gtk-icon-source: -gtk-icontheme('okp-process-working-symbolic');
        }

        /* OK Player III: unified top navigation, Home hero card, Video III transport, and opt-in palettes (#1329). */
        /* Seamless transparent top navigation bar across sidebar + editorial hero. */
        .okp-top-nav-bar {
            min-height: 42px;
            padding: 4px 14px;
            border-bottom: none;
            background: transparent;
        }

        .is-light .okp-top-nav-bar {
            background: transparent;
            border-bottom: none;
        }

        .is-dark .okp-top-nav-bar {
            background: transparent;
            border-bottom: none;
        }

        .okp-top-nav-pills {
            padding: 2px;
            border-radius: 999px;
        }

        .is-light .okp-top-nav-pills {
            background: @okp_light_surface_raised;
            border: 1px solid @okp_light_border_subtle;
        }

        .is-dark .okp-top-nav-pills {
            background: @okp_dark_surface_raised;
            border: 1px solid @okp_dark_border_subtle;
        }

        button.okp-top-nav-button,
        menubutton.okp-top-nav-button > button {
            min-height: 28px;
            padding: 2px 10px;
            border: none;
            border-radius: 999px;
            background: transparent;
            box-shadow: none;
            font-size: 12.5px;
            font-weight: 600;
        }

        .is-light button.okp-top-nav-button,
        .is-light menubutton.okp-top-nav-button > button {
            color: @okp_light_text_muted;
        }

        .is-dark button.okp-top-nav-button,
        .is-dark menubutton.okp-top-nav-button > button {
            color: @okp_dark_text_muted;
        }

        .is-light button.okp-top-nav-button.is-selected {
            background: @okp_light_accent;
            color: @okp_light_on_accent;
        }

        .is-dark button.okp-top-nav-button.is-selected {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        button.okp-return-video-pill {
            min-height: 28px;
            padding: 2px 12px;
            border-radius: 999px;
            box-shadow: none;
            font-size: 12px;
            font-weight: 650;
        }

        .is-light button.okp-return-video-pill {
            background: @okp_light_selected;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text;
        }

        .is-dark button.okp-return-video-pill {
            background: @okp_dark_selected;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text;
        }

        button.okp-video-nav-pill {
            min-height: 26px;
            padding: 2px 10px;
            border-radius: 999px;
            border: 1px solid rgba(255, 255, 255, 0.16);
            background: rgba(20, 22, 28, 0.56);
            box-shadow: none;
            color: rgba(255, 255, 255, 0.92);
            font-size: 12px;
            font-weight: 600;
        }

        button.okp-video-nav-pill:hover {
            background: rgba(255, 255, 255, 0.18);
        }

        /* Player III Chrome, StudioSidebar, Top Utility Capsule, Hero & Shelves (Omarchy). */
        .okp-studio-sidebar {
            transition: background 180ms ease;
        }

        .is-light .okp-studio-sidebar {
            background: @okp_light_sidebar_top;
            border-right: 1px solid @okp_light_sidebar_border;
            color: @okp_light_sidebar_ink;
        }

        .is-dark .okp-studio-sidebar {
            background: @okp_dark_sidebar_top;
            border-right: 1px solid @okp_dark_sidebar_border;
            color: @okp_dark_sidebar_ink;
        }

        .okp-studio-sidebar-topbar {
            padding: 0 10px 0 14px;
        }

        .okp-studio-sidebar-brand {
            padding: 0 10px 0 14px;
        }

        .okp-studio-sidebar-brand-title {
            font-size: 16px;
            font-weight: 700;
            letter-spacing: -0.02em;
        }

        .is-light .okp-sidebar-brand-mark { color: @okp_light_accent; }
        .is-dark .okp-sidebar-brand-mark { color: @okp_dark_accent; }

        separator.okp-studio-sidebar-divider {
            min-height: 1px;
            margin: 6px 12px;
        }
        .is-light separator.okp-studio-sidebar-divider { background: @okp_light_sidebar_border; }
        .is-dark separator.okp-studio-sidebar-divider { background: @okp_dark_sidebar_border; }

        .okp-studio-sidebar-footer {
            padding: 2px 10px 12px 10px;
        }

        .is-light .okp-studio-sidebar-brand-title { color: @okp_light_text; }
        .is-dark .okp-studio-sidebar-brand-title { color: @okp_dark_text; }

        .okp-studio-sidebar-list {
            padding: 0 10px 14px 10px;
        }

        .okp-studio-sidebar-section {
            padding: 18px 12px 4px 12px;
            font-size: 11.5px;
            font-weight: 700;
            letter-spacing: 0.2px;
            opacity: 0.72;
        }

        button.okp-studio-sidebar-row {
            min-height: 36px;
            min-width: 0;
            padding: 0 12px;
            border: none;
            border-radius: 10px;
            background: transparent;
            box-shadow: none;
            font-size: 14px;
            font-weight: 500;
            transition: background 120ms ease, color 120ms ease;
        }

        .is-light button.okp-studio-sidebar-row { color: @okp_light_sidebar_ink; }
        .is-dark button.okp-studio-sidebar-row { color: @okp_dark_sidebar_ink; }

        .is-light button.okp-studio-sidebar-row:hover {
            background: alpha(@okp_light_sidebar_active_bg, 0.58);
        }

        .is-dark button.okp-studio-sidebar-row:hover {
            background: alpha(@okp_dark_sidebar_active_bg, 0.45);
        }

        .is-light button.okp-studio-sidebar-row.is-selected {
            background: @okp_light_sidebar_active_bg;
            color: @okp_light_link;
            font-weight: 650;
            box-shadow: none;
        }

        .is-dark button.okp-studio-sidebar-row.is-selected {
            background: @okp_dark_sidebar_active_bg;
            color: @okp_dark_accent;
            font-weight: 650;
        }

        .okp-sidebar-live-dot {
            font-size: 9px;
            margin-left: 4px;
        }

        .is-light .okp-sidebar-live-dot { color: @okp_light_success; }
        .is-dark .okp-sidebar-live-dot { color: @okp_dark_success; }

        .okp-top-nav-bar {
            min-height: 42px;
            padding: 0 0 0 14px;
        }

        menubutton.okp-browse-menu-button > button {
            min-height: 28px;
            min-width: 0;
            padding: 0 10px;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            font-size: 13.5px;
            font-weight: 600;
        }

        .is-light menubutton.okp-browse-menu-button > button { color: @okp_light_text; }
        .is-dark menubutton.okp-browse-menu-button > button { color: @okp_dark_text; }
        .is-light menubutton.okp-browse-menu-button > button:hover {
            background: alpha(@okp_light_text, 0.06);
        }
        .is-dark menubutton.okp-browse-menu-button > button:hover {
            background: alpha(@okp_dark_text, 0.08);
        }

        .okp-top-nav-pills {
            padding: 3px;
            border-radius: 999px;
        }

        .is-light .okp-top-nav-pills {
            background: @okp_light_capsule_bg;
            border: 1px solid @okp_light_capsule_border;
        }

        .is-dark .okp-top-nav-pills {
            background: @okp_dark_capsule_bg;
            border: 1px solid @okp_dark_capsule_border;
        }

        button.okp-top-nav-button,
        menubutton.okp-top-nav-button > button {
            min-height: 26px;
            min-width: 0;
            padding: 0 14px;
            margin: 0 1px;
            border-radius: 999px;
            transition: background 120ms ease, color 120ms ease;
        }

        .is-light button.okp-top-nav-button:hover,
        .is-light menubutton.okp-top-nav-button > button:hover {
            background: alpha(@okp_light_text, 0.06);
            color: @okp_light_text;
        }

        .is-dark button.okp-top-nav-button:hover,
        .is-dark menubutton.okp-top-nav-button > button:hover {
            background: alpha(@okp_dark_text, 0.08);
            color: @okp_dark_text;
        }

        .is-light button.okp-top-nav-button.is-selected,
        .is-light button.okp-top-nav-button.is-selected:hover {
            background: @okp_light_accent;
            color: @okp_light_on_accent;
        }

        .is-dark button.okp-top-nav-button.is-selected,
        .is-dark button.okp-top-nav-button.is-selected:hover {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-top-utility-capsule {
            padding: 0;
            border-radius: 0;
            margin-right: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        .is-light .okp-top-utility-capsule,
        .is-dark .okp-top-utility-capsule {
            background: transparent;
            border: none;
            box-shadow: none;
        }

        button.okp-top-capsule-button,
        button.toggle.okp-top-capsule-button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            margin: 0;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            transition: background-color 140ms ease, color 140ms ease;
        }

        separator.okp-top-nav-divider {
            min-width: 1px;
            min-height: 14px;
            margin: 0 6px;
        }
        .is-light separator.okp-top-nav-divider { background: alpha(@okp_light_text, 0.14); }
        .is-dark separator.okp-top-nav-divider { background: alpha(@okp_dark_text, 0.16); }

        .is-light button.okp-top-capsule-button,
        .is-light button.toggle.okp-top-capsule-button { color: @okp_light_text_muted; }
        .is-dark button.okp-top-capsule-button,
        .is-dark button.toggle.okp-top-capsule-button { color: @okp_dark_text_muted; }

        .is-light button.okp-top-capsule-button:hover,
        .is-light button.toggle.okp-top-capsule-button:hover {
            background: alpha(@okp_light_text, 0.07);
            color: @okp_light_text;
        }

        .is-dark button.okp-top-capsule-button:hover,
        .is-dark button.toggle.okp-top-capsule-button:hover {
            background: alpha(@okp_dark_text, 0.09);
            color: @okp_dark_text;
        }

        .is-light button.toggle.okp-top-capsule-button.is-active,
        .is-light button.toggle.okp-top-capsule-button:checked {
            background: @okp_light_selected;
            color: @okp_light_link;
        }

        .is-dark button.toggle.okp-top-capsule-button.is-active,
        .is-dark button.toggle.okp-top-capsule-button:checked {
            background: @okp_dark_selected;
            color: @okp_dark_accent;
        }

        button.okp-top-nav-icon-button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            margin: 0;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            transition: background-color 140ms ease, color 140ms ease;
        }

        .is-light button.okp-top-nav-icon-button { color: @okp_light_text_muted; }
        .is-dark button.okp-top-nav-icon-button { color: @okp_dark_text_muted; }

        .is-light button.okp-top-nav-icon-button:hover {
            background: alpha(@okp_light_text, 0.07);
            color: @okp_light_text;
        }

        .is-dark button.okp-top-nav-icon-button:hover {
            background: alpha(@okp_dark_text, 0.09);
            color: @okp_dark_text;
        }

        /* Home Hero Editorial Wash & Typography */
        .okp-welcome-recents.okp-home-full-bleed {
            padding: 0;
        }

        .okp-home-hero {
            border-radius: 0;
            margin: 0;
            border: none;
        }

        .okp-home-hero-backdrop {
            background: @okp_dark_surface;
        }

        .is-light .okp-home-hero-backdrop {
            background: @okp_light_surface_raised;
        }

        .okp-home-hero-backdrop progressbar.okp-history-thumb-progress {
            opacity: 0;
        }

        .is-light .okp-home-hero-scrim {
            background: linear-gradient(
                90deg,
                @okp_light_canvas 0%,
                alpha(@okp_light_canvas, 0.94) 24%,
                alpha(@okp_light_canvas, 0.42) 44%,
                alpha(@okp_light_canvas, 0.0) 62%
            );
        }

        .is-dark .okp-home-hero-scrim {
            background: linear-gradient(
                90deg,
                @okp_dark_canvas 0%,
                alpha(@okp_dark_canvas, 0.94) 24%,
                alpha(@okp_dark_canvas, 0.42) 44%,
                alpha(@okp_dark_canvas, 0.0) 62%
            );
        }

        .is-light.is-home-hero .okp-top-nav-bar {
            background: linear-gradient(180deg, alpha(@okp_light_canvas, 0.56) 0%, transparent 100%);
        }
        .is-dark.is-home-hero .okp-top-nav-bar {
            background: linear-gradient(180deg, alpha(@okp_dark_canvas, 0.56) 0%, transparent 100%);
        }

        .is-light .okp-home-hero-bottom-fade {
            background: linear-gradient(180deg, transparent 52%, alpha(@okp_light_canvas, 0.72) 82%, @okp_light_canvas 100%);
        }

        .is-dark .okp-home-hero-bottom-fade {
            background: linear-gradient(180deg, transparent 52%, alpha(@okp_dark_canvas, 0.76) 82%, @okp_dark_canvas 100%);
        }

        .okp-home-hero-content {
            padding: 18px 36px 14px 36px;
        }

        .okp-home-hero-eyebrow {
            font-size: 11px;
            font-weight: 700;
            letter-spacing: 0.10em;
        }

        .is-light .okp-home-hero-eyebrow { color: @okp_light_accent; }
        .is-dark .okp-home-hero-eyebrow { color: @okp_dark_text_muted; }

        .is-light .okp-home-hero-title {
            font-family: inherit;
            font-size: 32px;
            font-weight: 700;
            letter-spacing: -0.025em;
            color: @okp_light_text;
        }

        .is-dark .okp-home-hero-title {
            font-family: inherit;
            font-size: 32px;
            font-weight: 700;
            letter-spacing: -0.025em;
            color: @okp_dark_text;
        }

        .okp-home-hero-meta {
            font-size: 13px;
            font-weight: 500;
        }

        .is-light .okp-home-hero-meta { color: @okp_light_text_muted; }
        .is-dark .okp-home-hero-meta { color: @okp_dark_text_muted; }

        .okp-home-hero-actions {
            margin-top: 8px;
        }

        button.okp-home-hero-button {
            min-height: 36px;
            min-width: 112px;
            padding: 0 20px;
            border: none;
            border-radius: 999px;
            box-shadow: none;
            font-size: 13.5px;
            font-weight: 650;
        }

        .is-light button.okp-home-hero-button {
            background: @okp_light_accent;
            color: @okp_light_on_accent;
        }

        .is-dark button.okp-home-hero-button {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        menubutton.okp-home-hero-circle-button > button {
            min-width: 36px;
            min-height: 36px;
            padding: 0;
            border-radius: 999px;
        }

        .is-light menubutton.okp-home-hero-circle-button > button {
            background: alpha(@okp_light_text, 0.08);
            border: none;
            color: @okp_light_text;
        }

        .is-dark menubutton.okp-home-hero-circle-button > button {
            background: alpha(@okp_dark_text, 0.10);
            border: none;
            color: @okp_dark_text;
        }

        .okp-home-hero-progress-row {
            margin-top: 6px;
        }

        progressbar.okp-home-hero-progress,
        progressbar.okp-home-hero-progress trough,
        progressbar.okp-home-hero-progress progress {
            min-height: 4px;
            border-radius: 999px;
            border: none;
        }

        .is-light progressbar.okp-home-hero-progress trough {
            background: alpha(@okp_light_text, 0.18);
        }

        .is-dark progressbar.okp-home-hero-progress trough {
            background: alpha(@okp_dark_text, 0.22);
        }

        .is-light progressbar.okp-home-hero-progress progress {
            background: @okp_light_accent;
        }

        .is-dark progressbar.okp-home-hero-progress progress {
            background: @okp_dark_accent;
        }

        .okp-home-hero-state {
            font-size: 11.5px;
            font-weight: 600;
        }

        .is-light .okp-home-hero-state { color: @okp_light_text_muted; }
        .is-dark .okp-home-hero-state { color: @okp_dark_text_muted; }

        button.okp-home-show-all-pill {
            min-height: 30px;
            padding: 0 14px;
            border-radius: 999px;
            font-size: 12.5px;
            font-weight: 600;
        }

        .is-light button.okp-home-show-all-pill {
            background: @okp_light_capsule_bg;
            border: 1px solid @okp_light_capsule_border;
            color: @okp_light_text;
        }

        .is-dark button.okp-home-show-all-pill {
            background: @okp_dark_capsule_bg;
            border: 1px solid @okp_dark_capsule_border;
            color: @okp_dark_text;
        }

        .okp-home-history-section {
            padding: 16px 36px 8px 36px;
        }

        .okp-home-movies-section {
            padding: 14px 36px 22px 36px;
        }

        button.okp-home-history-heading {
            font-size: 18px;
            font-weight: 700;
            padding: 2px 0;
            border: none;
            background: transparent;
            box-shadow: none;
        }

        .is-light button.okp-home-history-heading { color: @okp_light_text; }
        .is-dark button.okp-home-history-heading { color: @okp_dark_text; }
        .is-light button.okp-home-history-heading:hover { color: @okp_light_link; }
        .is-dark button.okp-home-history-heading:hover { color: @okp_dark_accent; }

        .okp-home-card-thumb {
            border-radius: 10px;
        }

        .okp-home-movie-poster {
            border-radius: 12px;
        }

        button.okp-home-movie-card {
            min-width: 150px;
        }

        .is-light .okp-home-movie-poster {
            border: 1px solid @okp_light_border_subtle;
            box-shadow: 0 3px 10px alpha(@okp_light_text, 0.08);
        }

        .is-dark .okp-home-movie-poster {
            border: 1px solid @okp_dark_border_subtle;
            box-shadow: 0 3px 10px rgba(0, 0, 0, 0.35);
        }

        button.okp-footer-pill-button {
            min-height: 26px;
            min-width: 0;
            padding: 2px 12px;
            margin-top: 4px;
            margin-bottom: 4px;
            margin-right: 6px;
            border-radius: 999px;
            box-shadow: none;
            font-size: 12px;
            font-weight: 550;
        }

        .is-light button.okp-footer-pill-button {
            background: @okp_light_footer_pill_bg;
            border: 1px solid @okp_light_capsule_border;
            color: @okp_light_text;
        }

        .is-dark button.okp-footer-pill-button {
            background: @okp_dark_footer_pill_bg;
            border: 1px solid @okp_dark_capsule_border;
            color: @okp_dark_text;
        }

        .okp-footer-divider {
            min-width: 1px;
            min-height: 14px;
            margin: 8px 4px;
        }

        .is-light .okp-footer-divider { background: @okp_light_border_subtle; }
        .is-dark .okp-footer-divider { background: @okp_dark_border_subtle; }

        .okp-history-filter-row {
            margin-top: 8px;
            margin-bottom: 4px;
        }

        button.okp-history-filter-chip {
            min-height: 28px;
            min-width: 0;
            padding: 0 13px;
            border-radius: 999px;
            font-size: 12.5px;
            font-weight: 500;
            border: none;
            box-shadow: none;
        }

        .is-light button.okp-history-filter-chip {
            background: @okp_light_footer_pill_bg;
            color: @okp_light_text_muted;
        }

        .is-dark button.okp-history-filter-chip {
            background: @okp_dark_footer_pill_bg;
            color: @okp_dark_text_muted;
        }

        .is-light button.okp-history-filter-chip.is-selected {
            background: @okp_light_accent;
            color: @okp_light_on_accent;
            font-weight: 600;
        }

        .is-dark button.okp-history-filter-chip.is-selected {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
            font-weight: 600;
        }

        /* Video mode: frosted chrome matches the active Light/Dark palette (Player III parity). */
        .okp-root.is-light.has-video-scrim .okp-window-title-scrim {
            background: linear-gradient(
                to bottom,
                rgba(10, 15, 24, 0.28),
                rgba(10, 15, 24, 0.09) 62%,
                transparent
            );
        }

        .okp-root.is-dark.has-video-scrim .okp-window-title-scrim {
            background: linear-gradient(
                to bottom,
                alpha(@okp_dark_canvas, 0.68),
                alpha(@okp_dark_canvas, 0.24) 62%,
                transparent
            );
        }

        .okp-root.is-light .okp-bottom-scrim {
            background: linear-gradient(
                to top,
                rgba(10, 15, 24, 0.24) 0%,
                rgba(10, 15, 24, 0.08) 55%,
                rgba(10, 15, 24, 0) 100%
            );
        }

        .okp-root.is-dark .okp-bottom-scrim {
            background: linear-gradient(
                to top,
                rgba(0, 0, 0, 0.56) 0%,
                rgba(0, 0, 0, 0.22) 55%,
                rgba(0, 0, 0, 0) 100%
            );
        }

        /* Video nav bar: architectural 10px glass matching title capsule & window controls. */
        .okp-video-nav-group {
            padding: 2px;
            min-height: 32px;
            border-radius: 10px;
        }

        .okp-root.is-light .okp-video-nav-group {
            border: 1px solid @okp_light_capsule_border;
            background: @okp_light_capsule_bg;
            box-shadow: 0 4px 16px rgba(16, 44, 76, 0.16);
        }

        .okp-root.is-dark .okp-video-nav-group {
            border: 1px solid @okp_dark_cinema_glass_border;
            background: @okp_dark_cinema_capsule_bg;
            box-shadow: 0 4px 16px rgba(0, 0, 0, 0.34);
        }

        .okp-video-title-capsule {
            min-height: 32px;
            padding: 0 14px;
            margin: 0 12px;
            border-radius: 10px;
            font-size: 12.5px;
            font-weight: 600;
        }
        .okp-root.is-light .okp-video-title-capsule {
            background: @okp_light_capsule_bg;
            border: 1px solid @okp_light_capsule_border;
            box-shadow: 0 4px 16px rgba(16, 44, 76, 0.16);
            color: @okp_light_text;
        }
        .okp-root.is-dark .okp-video-title-capsule {
            background: @okp_dark_cinema_capsule_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            box-shadow: 0 4px 16px rgba(0, 0, 0, 0.34);
            color: @okp_dark_text;
        }

        .okp-video-nav-group button.okp-video-nav-pill {
            min-height: 28px;
            min-width: 0;
            padding: 0 11px;
            border: none;
            border-radius: 8px;
            background: transparent;
            box-shadow: none;
            font-size: 12.5px;
            font-weight: 560;
            transition: background-color 140ms ease, color 140ms ease;
        }

        .okp-root.is-light .okp-video-nav-group button.okp-video-nav-pill {
            color: @okp_light_text;
            text-shadow: none;
        }

        .okp-root.is-dark .okp-video-nav-group button.okp-video-nav-pill {
            color: @okp_dark_text;
            text-shadow: 0 1px 2px rgba(0, 0, 0, 0.36);
        }

        .okp-root.is-light .okp-video-nav-group button.okp-video-nav-pill:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-video-nav-group button.okp-video-nav-pill:hover {
            background: rgba(255, 255, 255, 0.12);
            color: #ffffff;
        }

        .okp-root.is-light.has-video-scrim .okp-window-media-title {
            color: @okp_light_text;
            text-shadow: none;
        }

        .okp-root.is-dark.has-video-scrim .okp-window-media-title,
        .okp-root.is-dark .okp-window-media-title {
            color: @okp_dark_text;
            text-shadow: 0 1px 4px rgba(0, 0, 0, 0.65);
        }

        .okp-root.is-light.has-video-scrim .okp-player-window-controls button,
        .okp-root.is-light.has-video-scrim button.okp-player-window-control {
            color: @okp_light_text;
        }

        .okp-root.is-light.has-video-scrim .okp-player-window-controls button:hover,
        .okp-root.is-light.has-video-scrim button.okp-player-window-control:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .okp-root.is-light button.okp-player-window-pin.is-selected {
            background: @okp_light_selected;
            color: @okp_light_link;
        }

        .okp-root.is-light.has-video-scrim button.okp-player-window-close:hover,
        .okp-root.is-dark.has-video-scrim button.okp-player-window-close:hover {
            background: alpha(@okp_danger_fill, 0.86);
            color: #ffffff;
        }

        .okp-root.is-light .okp-status-toast {
            background: @okp_light_drawer_glass_bg;
            border: 1px solid @okp_light_osc_glass_border;
            box-shadow: 0 12px 32px rgba(16, 44, 76, 0.18), inset 0 1px 0 rgba(255, 255, 255, 0.72);
            color: @okp_light_text;
        }

        .okp-root.is-light button.okp-status-toast-path {
            color: @okp_light_link;
            text-decoration-color: alpha(@okp_light_link, 0.72);
        }

        .okp-root.is-light button.okp-status-toast-path:hover {
            background: alpha(@okp_light_text, 0.07);
            color: @okp_light_text;
        }

        .okp-root.is-light button.okp-status-toast-path:focus-visible {
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.62);
        }

        .okp-root.is-light button.okp-status-toast-path:disabled {
            color: alpha(@okp_light_text, 0.50);
            text-decoration-color: alpha(@okp_light_text, 0.30);
        }

        /* The theme's progress node carries a negative margin; with a zero-width fill that
           made GTK report a min width of -2 for the progress gizmo. */
        progressbar.okp-recent-progress progress,
        progressbar.okp-history-thumb-progress progress,
        progressbar.okp-history-row-progress progress,
        progressbar.okp-home-hero-progress progress,
        progressbar.okp-karaoke-progress progress {
            margin: 0;
            min-width: 0;
        }

        /* Jellyfin sign-in as a centred card, like Player III on macOS. */
        .okp-library-signin-card {
            padding: 28px 28px 24px 28px;
            border-radius: 16px;
        }

        .is-light .okp-library-signin-card {
            background: @okp_light_surface_raised;
            border: 1px solid @okp_light_border_subtle;
            box-shadow: 0 12px 34px alpha(@okp_light_text, 0.10);
        }

        .is-dark .okp-library-signin-card {
            background: @okp_dark_surface_raised;
            border: 1px solid @okp_dark_border_subtle;
            box-shadow: 0 16px 40px rgba(0, 0, 0, 0.42);
        }

        .okp-library-signin-card entry {
            min-height: 34px;
        }

        /* Light Home/History top chrome: no dark gradient scrim, crisp dark window control icons. */
        .okp-root.is-light:not(.has-video-scrim) .okp-window-title-scrim {
            background: transparent;
        }

        .okp-root.is-light:not(.has-video-scrim) .okp-player-window-controls button,
        .okp-root.is-light:not(.has-video-scrim) button.okp-player-window-control {
            color: @okp_light_text;
        }

        .okp-root.is-light:not(.has-video-scrim) .okp-player-window-controls button:hover,
        .okp-root.is-light:not(.has-video-scrim) button.okp-player-window-control:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        /* Floating 4-corner rounded frosted glass right panel (Light + Dark). */
        .okp-up-next-panel {
            border-radius: 16px;
            border-width: 1px;
        }

        .okp-root.is-light .okp-up-next-panel {
            background: @okp_light_drawer_glass_bg;
            border-color: @okp_light_osc_glass_border;
            box-shadow: 0 20px 48px rgba(16, 44, 76, 0.18), inset 0 1px 0 rgba(255, 255, 255, 0.78);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel {
            background: @okp_dark_cinema_drawer_bg;
            border-color: @okp_dark_cinema_glass_border;
            box-shadow: 0 22px 54px rgba(0, 0, 0, 0.56), inset 0 1px 0 rgba(255, 255, 255, 0.08);
            color: @okp_dark_text;
        }

        /* Video III frosted glass floating OSC panel */
        .okp-root.is-light .okp-controls {
            background: @okp_light_osc_glass_bg;
            border: 1px solid @okp_light_osc_glass_border;
            border-radius: 16px;
            box-shadow: 0 12px 36px rgba(16, 44, 76, 0.18), inset 0 1px 0 rgba(255, 255, 255, 0.45);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-controls {
            background: @okp_dark_cinema_glass_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            border-radius: 16px;
            box-shadow: 0 16px 42px rgba(0, 0, 0, 0.50);
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-controls .okp-time-label,
        .okp-root.is-light .okp-controls .okp-control-button,
        .okp-root.is-light .okp-controls menubutton.okp-control-button > button,
        .okp-root.is-light .okp-controls button.okp-volume-button,
        .okp-root.is-light .okp-controls button.okp-volume-readout {
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-controls .okp-time-label {
            color: @okp_light_text_muted;
        }

        .okp-root.is-light .okp-controls button.okp-control-button:disabled,
        .okp-root.is-light .okp-controls menubutton.okp-control-button:disabled > button {
            color: alpha(@okp_light_text, 0.36);
        }

        .okp-root.is-dark .okp-controls .okp-time-label,
        .okp-root.is-dark .okp-controls .okp-control-button,
        .okp-root.is-dark .okp-controls menubutton.okp-control-button > button,
        .okp-root.is-dark .okp-controls button.okp-volume-button,
        .okp-root.is-dark .okp-controls button.okp-volume-readout {
            color: @okp_dark_text;
        }

        .okp-root.is-dark .okp-controls .okp-time-label {
            color: @okp_dark_text_muted;
        }

        .okp-root.is-light .okp-controls button.okp-control-button:hover,
        .okp-root.is-light .okp-controls menubutton.okp-control-button > button:hover,
        .okp-root.is-light .okp-controls button.okp-volume-button:hover,
        .okp-root.is-light .okp-controls button.okp-volume-readout:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-controls button.okp-control-button:hover,
        .okp-root.is-dark .okp-controls menubutton.okp-control-button > button:hover,
        .okp-root.is-dark .okp-controls button.okp-volume-button:hover,
        .okp-root.is-dark .okp-controls button.okp-volume-readout:hover {
            background: rgba(255, 255, 255, 0.11);
            color: #ffffff;
        }

        .okp-root.is-light .okp-controls button.okp-control-button:active,
        .okp-root.is-light .okp-controls menubutton.okp-control-button > button:active,
        .okp-root.is-light .okp-controls button.okp-control-button:checked,
        .okp-root.is-light .okp-controls menubutton.okp-control-button > button:checked {
            background: @okp_light_selected;
            border-color: alpha(@okp_light_accent, 0.30);
            color: @okp_light_link;
        }

        .okp-root.is-light .okp-controls button.okp-control-button:focus-visible,
        .okp-root.is-light .okp-controls menubutton.okp-control-button > button:focus-visible {
            outline: none;
            box-shadow: 0 0 0 2px alpha(@okp_light_focus, 0.55);
        }

        .okp-root.is-light .okp-controls .okp-volume-icon {
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-controls .okp-volume-control.is-boosted .okp-volume-icon {
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-controls .okp-volume-control.is-muted .okp-volume-icon {
            color: alpha(@okp_light_text, 0.44);
        }

        .okp-root.is-light .okp-controls button.okp-volume-button:focus-visible,
        .okp-root.is-light .okp-controls button.okp-volume-readout:focus-visible {
            background: alpha(@okp_light_text, 0.08);
        }

        .okp-root.is-dark .okp-controls .okp-volume-icon {
            color: @okp_dark_text;
        }

        .okp-root.is-dark .okp-controls .okp-volume-control.is-boosted .okp-volume-icon {
            color: @okp_dark_text;
        }

        .okp-root.is-dark .okp-controls .okp-volume-control.is-muted .okp-volume-icon {
            color: alpha(@okp_dark_text, 0.46);
        }

        /* Circular 32px utility, mute, prev/next buttons inside the floating OSC. */
        .okp-controls button.okp-control-button:not(.okp-play-button):not(.okp-osc-panel-button),
        .okp-controls menubutton.okp-control-button:not(.okp-speed-chip) > button,
        .okp-controls button.okp-volume-button {
            min-width: 32px;
            min-height: 32px;
            padding: 0;
            border-radius: 999px;
            transition: background-color 140ms ease, color 140ms ease;
        }

        .okp-root.is-light .okp-controls menubutton.okp-speed-chip > button {
            min-height: 28px;
            padding: 0 10px;
            border-radius: 8px;
            background: transparent;
            border: none;
            color: @okp_light_text;
            font-weight: 600;
        }

        .okp-root.is-light .okp-controls menubutton.okp-speed-chip > button:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-controls menubutton.okp-speed-chip > button {
            min-height: 28px;
            padding: 0 10px;
            border-radius: 8px;
            background: transparent;
            border: none;
            color: @okp_dark_text;
            font-weight: 600;
        }

        .okp-root.is-dark .okp-controls menubutton.okp-speed-chip > button:hover {
            background: rgba(255, 255, 255, 0.11);
            color: #ffffff;
        }

        /* Floating volume readout pill anchored in the chrome overlay above the slider. */
        .okp-volume-readout-pill {
            padding: 2px 6px;
            min-height: 28px;
            border-radius: 10px;
            transition: opacity 140ms ease;
        }

        .okp-root.is-light .okp-volume-readout-pill {
            background: @okp_light_drawer_glass_bg;
            border: 1px solid @okp_light_osc_glass_border;
            box-shadow: 0 8px 22px rgba(16, 44, 76, 0.20), inset 0 1px 0 rgba(255, 255, 255, 0.80);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-volume-readout-pill {
            background: @okp_dark_cinema_drawer_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            box-shadow: 0 10px 26px rgba(0, 0, 0, 0.48), inset 0 1px 0 rgba(255, 255, 255, 0.08);
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-volume-readout-pill button.okp-volume-readout {
            min-width: 40px;
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-volume-readout-pill button.okp-volume-readout {
            min-width: 40px;
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-volume-readout-pill.is-boosted {
            border-color: alpha(@okp_light_warning, 0.48);
        }

        .okp-root.is-light .okp-volume-readout-pill.is-boosted button.okp-volume-readout {
            color: @okp_light_warning;
        }

        .okp-root.is-dark .okp-volume-readout-pill.is-boosted {
            border-color: alpha(@okp_dark_warning, 0.46);
        }

        .okp-root.is-dark .okp-volume-readout-pill.is-boosted button.okp-volume-readout {
            color: @okp_dark_warning;
        }

        .okp-root.is-light .okp-volume-readout-pill.is-muted button.okp-volume-readout {
            color: alpha(@okp_light_text, 0.50);
        }

        .okp-root.is-dark .okp-volume-readout-pill.is-muted button.okp-volume-readout {
            color: alpha(@okp_dark_text, 0.50);
        }

        .okp-root.is-light .okp-controls button.okp-volume-readout,
        .okp-root.is-dark .okp-controls button.okp-volume-readout {
            min-width: 40px;
        }

        .okp-root.is-light .okp-volume-capsule.is-boosted button.okp-volume-readout {
            color: @okp_light_warning;
        }

        .okp-root.is-dark .okp-volume-capsule.is-boosted button.okp-volume-readout {
            color: @okp_dark_warning;
        }

        .okp-root.is-light .okp-volume-capsule.is-muted button.okp-volume-readout {
            color: alpha(@okp_light_text, 0.54);
        }

        .okp-root.is-light entry.okp-volume-readout-input {
            background: rgba(255, 255, 255, 0.90);
            border: 1px solid @okp_light_accent;
            border-radius: 6px;
            color: @okp_light_text;
        }

        .okp-root.is-dark entry.okp-volume-readout-input {
            background: alpha(@okp_dark_canvas, 0.88);
            border: 1px solid @okp_dark_accent;
            border-radius: 6px;
            color: @okp_dark_text;
        }

        /* Themed seek hover preview card matching frosted glass OSC (Light + Dark). */
        .okp-root.is-light .okp-seek-preview {
            padding: 8px 10px;
            border-radius: 12px;
            background: @okp_light_drawer_glass_bg;
            border: 1px solid @okp_light_osc_glass_border;
            box-shadow: 0 14px 36px rgba(16, 44, 76, 0.22), inset 0 1px 0 rgba(255, 255, 255, 0.80);
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-seek-preview-thumb {
            border-radius: 8px;
            background: alpha(@okp_light_text, 0.08);
        }

        .okp-root.is-light .okp-seek-preview-time {
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-seek-preview-chapter {
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-seek-preview {
            padding: 8px 10px;
            border-radius: 12px;
            background: @okp_dark_cinema_drawer_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            box-shadow: 0 16px 40px rgba(0, 0, 0, 0.54), inset 0 1px 0 rgba(255, 255, 255, 0.08);
            color: @okp_dark_text;
        }

        .okp-root.is-dark .okp-seek-preview-thumb {
            border-radius: 8px;
            background: rgba(255, 255, 255, 0.08);
        }

        .okp-root.is-dark .okp-seek-preview-time {
            color: @okp_dark_text;
        }

        .okp-root.is-dark .okp-seek-preview-chapter {
            color: @okp_dark_text_muted;
        }

        .okp-root.is-light .okp-controls scale.okp-volume-slider slider {
            min-width: 12px;
            min-height: 12px;
            background: #ffffff;
            border: 1px solid alpha(@okp_light_text, 0.18);
            box-shadow: 0 1px 3px rgba(16, 44, 76, 0.22);
        }

        .okp-root.is-dark .okp-controls scale.okp-volume-slider slider {
            min-width: 12px;
            min-height: 12px;
            background: rgba(255, 255, 255, 0.96);
            border: none;
            box-shadow: 0 1px 4px rgba(0, 0, 0, 0.40);
        }

        .okp-root.is-light .okp-controls button.okp-play-button {
            background: @okp_light_accent;
            color: @okp_light_on_accent;
            border-radius: 999px;
            min-width: 42px;
            min-height: 42px;
            box-shadow: none;
        }

        .okp-root.is-light .okp-controls button.okp-play-button:hover {
            background: @okp_light_accent_hover;
        }

        .okp-root.is-dark .okp-controls button.okp-play-button {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
            border-radius: 999px;
            min-width: 42px;
            min-height: 42px;
            box-shadow: none;
        }

        .okp-root.is-dark .okp-controls button.okp-play-button:hover {
            background: shade(@okp_dark_accent, 0.90);
        }

        .okp-osc-thumb {
            border-radius: 6px;
        }

        .okp-root.is-light .okp-osc-thumb {
            background: alpha(@okp_light_text, 0.06);
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-osc-thumb {
            background: rgba(255, 255, 255, 0.08);
            border: 1px solid rgba(255, 255, 255, 0.14);
            color: rgba(255, 255, 255, 0.72);
        }

        .okp-osc-media-title {
            font-size: 12.5px;
            font-weight: 650;
        }

        .okp-root.is-light .okp-osc-media-title {
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-osc-media-title {
            color: @okp_dark_text;
        }

        .okp-osc-media-meta {
            font-size: 11px;
        }

        .okp-root.is-light .okp-osc-media-meta {
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-osc-media-meta {
            color: @okp_dark_text_muted;
        }

        .okp-osc-panel-divider {
            min-width: 1px;
        }

        .okp-root.is-light .okp-osc-panel-divider {
            background: @okp_light_border_subtle;
        }

        .okp-root.is-dark .okp-osc-panel-divider {
            background: rgba(255, 255, 255, 0.14);
        }

        button.okp-osc-panel-button {
            min-height: 30px;
            padding: 3px 10px;
            border-radius: 8px;
            border: none;
            background: transparent;
            box-shadow: none;
            font-size: 12px;
            font-weight: 600;
            transition: background-color 140ms ease, color 140ms ease;
        }

        button.okp-osc-panel-button.is-pair-start,
        button.okp-osc-panel-button.is-pair-end {
            border-radius: 8px;
        }

        .okp-root.is-light button.okp-osc-panel-button.is-pair-start,
        .okp-root.is-light button.okp-osc-panel-button.is-pair-end {
            background: transparent;
            border: none;
            color: @okp_light_text;
        }

        .okp-root.is-dark button.okp-osc-panel-button.is-pair-start,
        .okp-root.is-dark button.okp-osc-panel-button.is-pair-end {
            background: transparent;
            border: none;
            color: @okp_dark_text;
        }

        .okp-root.is-light button.okp-osc-panel-button:hover {
            background: alpha(@okp_light_text, 0.08);
        }
        .okp-root.is-dark button.okp-osc-panel-button:hover {
            background: rgba(255, 255, 255, 0.10);
        }

        .okp-osc-bar.is-compact-panels button.okp-osc-panel-button {
            min-width: 32px;
            padding: 3px 8px;
        }

        .okp-root.is-light button.okp-osc-panel-button.is-selected {
            background: @okp_light_selected;
            border: none;
            color: @okp_light_link;
        }

        .okp-root.is-dark button.okp-osc-panel-button.is-selected {
            background: alpha(@okp_dark_accent, 0.18);
            border: none;
            color: @okp_dark_accent;
        }

        /* Video OSC popovers (Speed, Subtitles, Audio, More): follow active Light/Dark palette. */
        .okp-root.is-light .okp-bottom-chrome popover.okp-track-popover > contents,
        .okp-root.is-light .okp-bottom-chrome popover.okp-track-popover contents,
        popover.okp-track-popover.is-light > contents,
        popover.okp-track-popover.is-light contents {
            background: @okp_light_drawer_glass_bg;
            border: 1px solid @okp_light_osc_glass_border;
            border-radius: 12px;
            box-shadow: 0 16px 40px rgba(16, 44, 76, 0.18), inset 0 1px 0 rgba(255, 255, 255, 0.72);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-bottom-chrome popover.okp-track-popover > contents,
        .okp-root.is-dark .okp-bottom-chrome popover.okp-track-popover contents,
        popover.okp-track-popover.is-dark > contents,
        popover.okp-track-popover.is-dark contents {
            background: @okp_dark_cinema_drawer_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            border-radius: 12px;
            box-shadow: 0 18px 46px rgba(0, 0, 0, 0.54);
            color: @okp_dark_text;
        }

        popover.okp-track-popover.is-light .okp-track-popover-content,
        popover.okp-track-popover.is-light .okp-track-popover-scroll,
        popover.okp-track-popover.is-light .okp-up-next-actions-popover {
            background: transparent;
            border: none;
            color: @okp_light_text;
        }

        popover.okp-track-popover.is-dark .okp-track-popover-content,
        popover.okp-track-popover.is-dark .okp-track-popover-scroll,
        popover.okp-track-popover.is-dark .okp-up-next-actions-popover {
            background: transparent;
            border: none;
            color: @okp_dark_text;
        }

        popover.okp-track-popover.is-light .okp-track-popover-title,
        popover.okp-track-popover.is-light button.okp-track-row,
        popover.okp-track-popover.is-light button.okp-up-next-menu-action,
        popover.okp-track-popover.is-light button.okp-scribe-row,
        popover.okp-track-popover.is-light .okp-subtitle-action-icon,
        popover.okp-track-popover.is-light .okp-quick-delay-label {
            color: @okp_light_text;
        }

        popover.okp-track-popover.is-dark .okp-track-popover-title,
        popover.okp-track-popover.is-dark button.okp-track-row,
        popover.okp-track-popover.is-dark button.okp-up-next-menu-action,
        popover.okp-track-popover.is-dark button.okp-scribe-row,
        popover.okp-track-popover.is-dark .okp-subtitle-action-icon,
        popover.okp-track-popover.is-dark .okp-quick-delay-label {
            color: @okp_dark_text;
        }

        popover.okp-track-popover.is-light .okp-track-group-title,
        popover.okp-track-popover.is-light .okp-track-subgroup-title,
        popover.okp-track-popover.is-light .okp-audio-track-detail,
        popover.okp-track-popover.is-light .okp-track-empty,
        popover.okp-track-popover.is-light .okp-subtitle-preset-status,
        popover.okp-track-popover.is-light .okp-quick-preference-footer {
            color: @okp_light_text_muted;
        }

        popover.okp-track-popover.is-dark .okp-track-group-title,
        popover.okp-track-popover.is-dark .okp-track-subgroup-title,
        popover.okp-track-popover.is-dark .okp-audio-track-detail,
        popover.okp-track-popover.is-dark .okp-track-empty,
        popover.okp-track-popover.is-dark .okp-subtitle-preset-status,
        popover.okp-track-popover.is-dark .okp-quick-preference-footer {
            color: @okp_dark_text_muted;
        }

        popover.okp-track-popover.is-light button.okp-track-row:hover,
        popover.okp-track-popover.is-light button.okp-up-next-menu-action:hover,
        popover.okp-track-popover.is-light button.okp-scribe-row:hover {
            background: alpha(@okp_light_text, 0.06);
            color: @okp_light_text;
        }

        popover.okp-track-popover.is-light button.okp-track-row:active {
            background: alpha(@okp_light_text, 0.11);
        }

        popover.okp-track-popover.is-dark button.okp-track-row:hover,
        popover.okp-track-popover.is-dark button.okp-up-next-menu-action:hover,
        popover.okp-track-popover.is-dark button.okp-scribe-row:hover {
            background: rgba(255, 255, 255, 0.09);
            color: #ffffff;
        }

        popover.okp-track-popover.is-dark button.okp-track-row:active {
            background: rgba(255, 255, 255, 0.14);
        }

        popover.okp-track-popover.is-light button.okp-track-row.is-selected {
            background: @okp_light_selected;
            border-color: alpha(@okp_light_accent, 0.28);
            color: @okp_light_link;
        }

        popover.okp-track-popover.is-dark button.okp-track-row.is-selected {
            background: alpha(@okp_dark_accent, 0.22);
            border-color: alpha(@okp_dark_accent, 0.36);
            color: @okp_dark_text;
        }

        popover.okp-track-popover.is-light button.okp-track-row:disabled {
            color: alpha(@okp_light_text, 0.38);
        }

        popover.okp-track-popover.is-dark button.okp-track-row:disabled {
            color: rgba(255, 255, 255, 0.38);
        }

        popover.okp-track-popover.is-light .okp-track-check,
        popover.okp-track-popover.is-light .okp-quick-delay-value,
        popover.okp-track-popover.is-light .okp-scribe-icon,
        popover.okp-track-popover.is-light .okp-scribe-spinner {
            color: @okp_light_link;
        }

        popover.okp-track-popover.is-dark .okp-track-check,
        popover.okp-track-popover.is-dark .okp-quick-delay-value,
        popover.okp-track-popover.is-dark .okp-scribe-icon,
        popover.okp-track-popover.is-dark .okp-scribe-spinner {
            color: @okp_dark_accent;
        }

        popover.okp-track-popover.is-light .okp-subtitle-action-badge {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        popover.okp-track-popover.is-dark .okp-subtitle-action-badge {
            background: rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.90);
        }

        popover.okp-track-popover.is-light .okp-track-divider {
            background: @okp_light_border_subtle;
        }

        popover.okp-track-popover.is-dark .okp-track-divider {
            background: rgba(255, 255, 255, 0.12);
        }

        popover.okp-track-popover.is-light button.okp-quick-style-button,
        popover.okp-track-popover.is-light button.okp-quick-delay-button {
            background: alpha(@okp_light_text, 0.07);
            color: @okp_light_text;
        }

        popover.okp-track-popover.is-light button.okp-quick-style-button:hover,
        popover.okp-track-popover.is-light button.okp-quick-delay-button:hover {
            background: alpha(@okp_light_text, 0.13);
        }

        popover.okp-track-popover.is-dark button.okp-quick-style-button,
        popover.okp-track-popover.is-dark button.okp-quick-delay-button {
            background: rgba(255, 255, 255, 0.09);
            color: rgba(255, 255, 255, 0.94);
        }

        popover.okp-track-popover.is-dark button.okp-quick-style-button:hover,
        popover.okp-track-popover.is-dark button.okp-quick-delay-button:hover {
            background: rgba(255, 255, 255, 0.16);
        }

        popover.okp-command-popover.is-light > contents,
        popover.okp-command-popover.is-light contents,
        popover.okp-command-popover.is-light .okp-command-surface {
            background: @okp_light_drawer_glass_bg;
            border-color: @okp_light_osc_glass_border;
            box-shadow: 0 16px 40px rgba(16, 44, 76, 0.18), inset 0 1px 0 rgba(255, 255, 255, 0.72);
            color: @okp_light_text;
        }

        popover.okp-command-popover.is-light button.okp-command-row.is-selected {
            background: @okp_light_selected;
            border-color: alpha(@okp_light_accent, 0.28);
            color: @okp_light_link;
        }

        popover.okp-command-popover.is-light .okp-track-check {
            color: @okp_light_link;
        }

        popover.okp-track-popover button.okp-track-row,
        popover.okp-track-popover button.okp-up-next-menu-action,
        popover.okp-track-popover button.okp-scribe-row,
        popover.okp-command-popover button.okp-command-row {
            border-radius: 7px;
        }

        popover.okp-command-popover.is-dark > contents,
        popover.okp-command-popover.is-dark contents,
        popover.okp-command-popover.is-dark .okp-command-surface {
            background: @okp_dark_cinema_drawer_bg;
            border-color: @okp_dark_cinema_glass_border;
        }

        popover.okp-command-popover.is-dark button.okp-command-row.is-selected {
            background: alpha(@okp_dark_accent, 0.22);
            border-color: alpha(@okp_dark_accent, 0.36);
            color: @okp_dark_text;
        }

        popover.okp-command-popover.is-dark .okp-track-check {
            color: @okp_dark_accent;
        }

        .okp-volume-capsule.is-inline {
            padding: 0;
            border: none;
            background: transparent;
            box-shadow: none;
            opacity: 1;
            transform: none;
        }

        .okp-palette-segmented button.okp-settings-segment-button {
            padding: 0 10px;
        }

        .okp-appearance-preview-card {
            padding: 14px 16px 16px 16px;
            border-radius: 12px;
            background: @okp_light_surface;
            border: 1px solid @okp_light_border_subtle;
        }

        .okp-appearance-scene {
            border-radius: 10px;
        }

        button.okp-palette-swatch {
            min-width: 58px;
            padding: 3px 4px;
            border: none;
            border-radius: 12px;
            background: transparent;
            box-shadow: none;
        }

        button.okp-palette-swatch:hover {
            background: alpha(@okp_light_text, 0.04);
        }

        .okp-palette-swatch-tile {
            border-radius: 10px;
            border: 2px solid @okp_light_border_subtle;
        }

        button.okp-palette-swatch.is-selected .okp-palette-swatch-tile {
            border-color: @okp_light_accent;
            box-shadow: 0 2px 10px alpha(@okp_light_accent, 0.22);
        }

        .okp-palette-swatch-label {
            margin-top: 5px;
            font-size: 11.5px;
            font-weight: 500;
            color: @okp_light_text_muted;
        }

        button.okp-palette-swatch.is-selected .okp-palette-swatch-label {
            font-weight: 700;
            color: @okp_light_text;
        }

        .okp-appearance-caption {
            margin-top: 4px;
            font-size: 11.5px;
            color: @okp_light_text_muted;
        }

        window.okp-settings-window.is-dark .okp-info-section,
        window.okp-settings-window.is-dark .okp-appearance-preview-card {
            background: @okp_dark_surface;
            border-color: @okp_dark_border_subtle;
        }

        window.okp-settings-window.is-dark button.okp-palette-swatch:hover {
            background: alpha(@okp_dark_text, 0.06);
        }

        window.okp-settings-window.is-dark .okp-palette-swatch-tile {
            border-color: @okp_dark_border_subtle;
        }

        window.okp-settings-window.is-dark button.okp-palette-swatch.is-selected .okp-palette-swatch-tile {
            border-color: @okp_dark_accent;
            box-shadow: 0 2px 12px alpha(@okp_dark_accent, 0.24);
        }

        window.okp-settings-window.is-dark .okp-palette-swatch-label,
        window.okp-settings-window.is-dark .okp-appearance-caption {
            color: @okp_dark_text_muted;
        }

        window.okp-settings-window.is-dark button.okp-palette-swatch.is-selected .okp-palette-swatch-label {
            color: @okp_dark_text;
        }

        .okp-integration-state-pill.is-neutral {
            background: alpha(@okp_light_text, 0.07);
            color: @okp_light_text_muted;
        }

        button.okp-settings-primary-button {
            min-height: 32px;
            padding: 0 14px;
            border-radius: 8px;
            font-size: 12.5px;
            font-weight: 650;
            box-shadow: none;
            background: @okp_light_accent;
            border: 1px solid @okp_light_accent;
            color: @okp_light_on_accent;
        }

        button.okp-settings-primary-button:hover {
            background: @okp_light_accent_hover;
        }

        button.okp-settings-primary-button:disabled {
            opacity: 0.48;
        }

        window.okp-settings-window.is-dark .okp-integration-state-pill.is-neutral {
            background: alpha(@okp_dark_text, 0.10);
            color: @okp_dark_text_muted;
        }

        window.okp-settings-window.is-dark button.okp-settings-primary-button {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        window.okp-settings-window.is-dark button.okp-settings-primary-button:hover {
            background: shade(@okp_dark_accent, 0.90);
        }

        window.okp-settings-window.is-dark .okp-integration-state-pill.is-good {
            background: alpha(@okp_dark_success, 0.16);
            color: @okp_dark_success;
        }

        window.okp-settings-window.is-dark .okp-integration-state-pill.is-warning {
            background: alpha(@okp_dark_warning, 0.16);
            color: @okp_dark_warning;
        }

        window.okp-settings-window.is-dark .okp-integration-state-pill.is-bad {
            background: alpha(@okp_dark_danger, 0.16);
            color: @okp_dark_danger;
        }

        /* Keep Home hero + shelf + actions comfortably visible above the footer without clipping. */
        .okp-welcome-recents {
            padding: 16px 32px 24px;
        }

        .okp-welcome-recents .okp-recents-shelf {
            margin-top: 10px;
        }

        .okp-welcome-recents .okp-welcome-action-row {
            margin-top: 14px;
        }

        /* Palette-accurate progress bars and primary buttons in Light and Dark schemes. */
        .is-light progressbar.okp-recent-progress progress {
            background: @okp_light_accent;
        }

        .is-dark progressbar.okp-recent-progress progress {
            background: @okp_dark_accent;
        }

        .is-dark button.okp-idle-primary-button {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .is-dark button.okp-idle-primary-button:hover {
            background: @okp_dark_accent_hover;
        }

        /* Chapters / Up Next shared frosted glass right drawer (Light + Dark). */
        .okp-up-next-panel .okp-side-panel-header {
            padding: 8px 10px 6px 10px;
        }
        .okp-up-next-panel .okp-up-next-list {
            padding-bottom: 14px;
        }

        .okp-root.is-light .okp-up-next-panel .okp-side-panel-header {
            border-bottom: 1px solid @okp_light_border_subtle;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-side-panel-header {
            border-bottom: 1px solid rgba(255, 255, 255, 0.10);
        }

        .okp-root.is-light .okp-up-next-panel .okp-side-panel-tabs {
            padding: 3px;
            border-radius: 10px;
            background: alpha(@okp_light_text, 0.07);
        }

        .okp-root.is-dark .okp-up-next-panel .okp-side-panel-tabs {
            padding: 3px;
            border-radius: 10px;
            background: rgba(255, 255, 255, 0.08);
        }

        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-tab {
            min-height: 30px;
            padding: 0 10px;
            border-radius: 7px;
            color: @okp_light_text_muted;
            font-size: 12.5px;
            font-weight: 600;
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-tab {
            min-height: 30px;
            padding: 0 10px;
            border-radius: 7px;
            color: rgba(255, 255, 255, 0.68);
            font-size: 12.5px;
            font-weight: 600;
        }

        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-tab:hover {
            background: alpha(@okp_light_text, 0.06);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-tab:hover {
            background: rgba(255, 255, 255, 0.10);
            color: #ffffff;
        }

        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-tab.is-selected {
            background: #ffffff;
            color: @okp_light_text;
            box-shadow: 0 1px 4px rgba(16, 44, 76, 0.14);
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-tab.is-selected {
            background: rgba(255, 255, 255, 0.17);
            color: #ffffff;
            box-shadow: 0 1px 4px rgba(0, 0, 0, 0.30);
        }

        .okp-up-next-panel button.okp-side-panel-close {
            min-width: 28px;
            min-height: 28px;
            padding: 0;
            border-radius: 999px;
        }

        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-close {
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-close {
            color: rgba(255, 255, 255, 0.68);
        }

        .okp-root.is-light .okp-up-next-panel button.okp-side-panel-close:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-side-panel-close:hover {
            background: rgba(255, 255, 255, 0.12);
            color: #ffffff;
        }

        .okp-up-next-panel .okp-panel-heading-row {
            padding: 8px 14px 4px 14px;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-file,
        .okp-root.is-light .okp-up-next-panel .okp-now-playing-title,
        .okp-root.is-light .okp-up-next-panel label {
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-file,
        .okp-root.is-dark .okp-up-next-panel .okp-now-playing-title,
        .okp-root.is-dark .okp-up-next-panel label {
            color: rgba(255, 255, 255, 0.94);
        }

        .okp-root.is-light .okp-up-next-panel .okp-panel-heading {
            color: @okp_light_text_muted;
            font-size: 10.5px;
            font-weight: 700;
            letter-spacing: 0.06em;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-panel-heading {
            color: rgba(255, 255, 255, 0.56);
            font-size: 10.5px;
            font-weight: 700;
            letter-spacing: 0.06em;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-marker,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-index,
        .okp-root.is-light .okp-up-next-panel .okp-chapter-index,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-source-icon,
        .okp-root.is-light .okp-up-next-panel .okp-panel-empty,
        .okp-root.is-light .okp-up-next-panel .okp-panel-caption,
        .okp-root.is-light .okp-up-next-panel .okp-detect-subtitle,
        .okp-root.is-light .okp-up-next-panel .okp-detect-status,
        .okp-root.is-light .okp-up-next-panel .okp-detect-status-icon,
        .okp-root.is-light .okp-up-next-panel .okp-interval-row .okp-interval-icon,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-drag-handle {
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-marker,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-index,
        .okp-root.is-dark .okp-up-next-panel .okp-chapter-index,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-source-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-panel-empty,
        .okp-root.is-dark .okp-up-next-panel .okp-panel-caption,
        .okp-root.is-dark .okp-up-next-panel .okp-detect-subtitle,
        .okp-root.is-dark .okp-up-next-panel .okp-detect-status,
        .okp-root.is-dark .okp-up-next-panel .okp-detect-status-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-interval-row .okp-interval-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-drag-handle {
            color: rgba(255, 255, 255, 0.62);
        }

        .okp-up-next-panel .okp-up-next-drag-handle {
            opacity: 0.24;
            transition: opacity 140ms ease, color 140ms ease;
        }

        .okp-up-next-panel .okp-up-next-row:hover .okp-up-next-drag-handle,
        .okp-up-next-panel .okp-up-next-row.is-drop-target .okp-up-next-drag-handle {
            opacity: 1;
        }

        .okp-up-next-panel .okp-up-next-row {
            margin: 2px 8px;
            padding: 7px 9px;
            border-radius: 10px;
            border: 1px solid transparent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row {
            color: @okp_light_text;
            outline: none;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row {
            color: rgba(255, 255, 255, 0.94);
            outline: none;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row:focus-visible,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row:focus-visible {
            outline: 2px solid alpha(@okp_light_focus, 0.72);
            outline-offset: -2px;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row:focus-visible,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row:focus-visible {
            outline: 2px solid alpha(@okp_dark_focus, 0.78);
            outline-offset: -2px;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row:hover {
            background: alpha(@okp_light_text, 0.055);
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row:hover {
            background: rgba(255, 255, 255, 0.08);
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row:hover .okp-up-next-drag-handle {
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row:hover .okp-up-next-drag-handle {
            color: #ffffff;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-current {
            background: @okp_light_selected;
            border: none;
            box-shadow: none;
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-current {
            background: alpha(@okp_dark_accent, 0.15);
            border: none;
            box-shadow: none;
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-current .okp-up-next-file {
            color: @okp_light_text;
            font-weight: 650;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-current .okp-up-next-file {
            color: #ffffff;
            font-weight: 650;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-current .okp-up-next-marker,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-current .okp-up-next-source-icon,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-current .okp-chapter-index {
            color: @okp_light_link;
            font-weight: 650;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-current .okp-up-next-marker,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-current .okp-up-next-source-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-current .okp-chapter-index {
            color: @okp_dark_accent;
            font-weight: 650;
        }

        .okp-root.is-light .okp-up-next-panel .okp-chapter-current-rail {
            background: @okp_light_accent;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-chapter-current-rail {
            background: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-current .okp-chapter-thumb {
            border: 1px solid alpha(@okp_light_text, 0.08);
            box-shadow: none;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-current .okp-chapter-thumb {
            border: 1px solid rgba(255, 255, 255, 0.10);
            box-shadow: none;
        }

        .okp-chapter-time-badge {
            padding: 1px 5px;
            border-radius: 5px;
            background: rgba(10, 12, 16, 0.80);
            color: #ffffff;
            font-size: 10.5px;
            font-weight: 650;
            font-feature-settings: 'tnum';
        }

        .okp-root.is-light .okp-up-next-panel .okp-chapter-now-label {
            background: alpha(@okp_light_accent, 0.14);
            color: @okp_light_link;
            padding: 1px 6px;
            border-radius: 5px;
            font-size: 10.5px;
            font-weight: 700;
            letter-spacing: 0.02em;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-chapter-now-label {
            background: alpha(@okp_dark_accent, 0.18);
            color: @okp_dark_accent;
            padding: 1px 6px;
            border-radius: 5px;
            font-size: 10.5px;
            font-weight: 700;
            letter-spacing: 0.02em;
        }

        .okp-root.is-light .okp-up-next-panel .okp-chapter-time-badge,
        .okp-root.is-dark .okp-up-next-panel .okp-chapter-time-badge {
            color: #ffffff;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-behind,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-behind .okp-up-next-file {
            color: alpha(@okp_light_text, 0.48);
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-behind,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-behind .okp-up-next-file {
            color: rgba(255, 255, 255, 0.48);
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-behind:hover,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-behind:hover .okp-up-next-file {
            background: alpha(@okp_light_text, 0.05);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-behind:hover,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-behind:hover .okp-up-next-file {
            background: rgba(255, 255, 255, 0.06);
            color: rgba(255, 255, 255, 0.90);
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-row.is-drop-target {
            background: @okp_light_selected;
            border-color: alpha(@okp_light_accent, 0.62);
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-row.is-drop-target {
            background: alpha(@okp_dark_accent, 0.24);
            border-color: alpha(@okp_dark_accent, 0.62);
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-interval-row {
            background: alpha(@okp_light_text, 0.04);
            border-color: @okp_light_border_subtle;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-interval-row {
            background: rgba(255, 255, 255, 0.04);
            border-color: rgba(255, 255, 255, 0.12);
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-panel-empty-row,
        .okp-root.is-light .okp-up-next-panel .okp-detect-status-row {
            background: alpha(@okp_light_text, 0.04);
            border-color: @okp_light_border_subtle;
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-panel-empty-row,
        .okp-root.is-dark .okp-up-next-panel .okp-detect-status-row {
            background: rgba(255, 255, 255, 0.06);
            border-color: rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.68);
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-detect-row,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-files-row {
            background: @okp_light_selected;
            border-color: alpha(@okp_light_accent, 0.30);
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-detect-row,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row {
            background: alpha(@okp_dark_accent, 0.14);
            border-color: alpha(@okp_dark_accent, 0.36);
            color: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-detect-row:hover,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-files-row:hover {
            background: alpha(@okp_light_accent, 0.16);
            border-color: alpha(@okp_light_accent, 0.48);
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-detect-row:hover,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-files-row:hover {
            background: alpha(@okp_dark_accent, 0.22);
            border-color: alpha(@okp_dark_accent, 0.56);
        }

        .okp-root.is-light .okp-up-next-panel .okp-detect-row .okp-detect-icon,
        .okp-root.is-light .okp-up-next-panel .okp-add-files-row .okp-add-files-icon,
        .okp-root.is-light .okp-up-next-panel .okp-now-playing-state,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-watched-icon,
        .okp-root.is-light .okp-up-next-panel .okp-bookmark-row .okp-bookmark-icon {
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-detect-row .okp-detect-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-add-files-row .okp-add-files-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-now-playing-state,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-watched-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-bookmark-row .okp-bookmark-icon {
            color: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row {
            margin: 6px 8px 10px 8px;
            padding: 8px 10px;
            border-radius: 10px;
            background: alpha(@okp_light_accent, 0.07);
            border: 1px dashed alpha(@okp_light_accent, 0.42);
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row {
            margin: 6px 8px 10px 8px;
            padding: 8px 10px;
            border-radius: 10px;
            background: alpha(@okp_dark_accent, 0.09);
            border: 1px dashed alpha(@okp_dark_accent, 0.42);
            color: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row:hover {
            background: alpha(@okp_light_accent, 0.14);
            border-color: alpha(@okp_light_accent, 0.66);
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row:hover {
            background: alpha(@okp_dark_accent, 0.18);
            border-color: alpha(@okp_dark_accent, 0.68);
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row .okp-add-bookmark-icon,
        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row label {
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row .okp-add-bookmark-icon,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-add-bookmark-row label {
            color: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-now-playing-pinned-row {
            background: @okp_light_selected;
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-now-playing-pinned-row {
            background: alpha(@okp_dark_accent, 0.18);
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-up-next-panel .okp-up-next-list row.okp-now-playing-pinned-row .okp-now-playing-title {
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-up-next-list row.okp-now-playing-pinned-row .okp-now-playing-title {
            color: #ffffff;
        }

        .okp-root.is-light .okp-up-next-panel .okp-now-playing-thumb {
            background: linear-gradient(135deg, alpha(@okp_light_accent, 0.16), alpha(@okp_light_text, 0.08));
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-now-playing-thumb {
            background: linear-gradient(135deg, alpha(@okp_dark_accent, 0.24), alpha(@okp_dark_surface_raised, 0.72));
            color: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-chapter-thumb {
            min-width: 92px;
            min-height: 52px;
            border-radius: 7px;
            background: alpha(@okp_light_text, 0.06);
            border: 1px solid alpha(@okp_light_text, 0.08);
            color: alpha(@okp_light_text, 0.44);
        }

        .okp-root.is-dark .okp-up-next-panel .okp-chapter-thumb {
            min-width: 92px;
            min-height: 52px;
            border-radius: 7px;
            background: rgba(0, 0, 0, 0.35);
            border: 1px solid rgba(255, 255, 255, 0.10);
            color: rgba(255, 255, 255, 0.56);
        }

        .okp-root.is-light .okp-up-next-panel .okp-now-badge {
            background: @okp_light_accent;
            color: @okp_light_on_accent;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-now-badge {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        .okp-root.is-light .okp-up-next-panel .okp-next-badge {
            background: @okp_light_selected;
            color: @okp_light_link;
        }

        .okp-root.is-dark .okp-up-next-panel .okp-next-badge {
            background: alpha(@okp_dark_accent, 0.20);
            color: @okp_dark_accent;
        }

        .okp-root.is-light .okp-up-next-panel menubutton.okp-up-next-actions-menu > button,
        .okp-root.is-light .okp-up-next-panel button.okp-up-next-action-button {
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-up-next-panel menubutton.okp-up-next-actions-menu > button,
        .okp-root.is-dark .okp-up-next-panel button.okp-up-next-action-button {
            color: rgba(255, 255, 255, 0.66);
        }

        .okp-root.is-light .okp-up-next-panel menubutton.okp-up-next-actions-menu > button:hover,
        .okp-root.is-light .okp-up-next-panel button.okp-up-next-action-button:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel menubutton.okp-up-next-actions-menu > button:hover,
        .okp-root.is-dark .okp-up-next-panel button.okp-up-next-action-button:hover {
            background: rgba(255, 255, 255, 0.11);
            color: #ffffff;
        }

        /* Avoid double borders inside popovers (outer popover > contents owns border & glass). */
        .okp-root.is-light .okp-up-next-panel .okp-up-next-actions-popover,
        .okp-root.is-dark .okp-up-next-panel .okp-up-next-actions-popover {
            background: transparent;
            border: none;
        }

        .okp-root.is-light .okp-up-next-panel button.okp-up-next-menu-action {
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-up-next-menu-action {
            color: #ffffff;
        }

        .okp-root.is-light .okp-up-next-panel button.okp-up-next-menu-action:hover {
            background: alpha(@okp_light_text, 0.07);
        }

        .okp-root.is-dark .okp-up-next-panel button.okp-up-next-menu-action:hover {
            background: rgba(255, 255, 255, 0.10);
        }

        .okp-root.is-light .okp-up-next-panel scrollbar slider {
            background: alpha(@okp_light_text, 0.22);
        }

        .okp-root.is-dark .okp-up-next-panel scrollbar slider {
            background: rgba(255, 255, 255, 0.24);
        }

        /* ===== Omarchy / Hyprland Unified Design System Overrides ===== */
        .okp-root, .okp-settings-window, popover {
            font-family: 'Adwaita Sans', 'Inter', 'Cantarell', 'Noto Sans', sans-serif;
        }

        /* Remove mouse-click dashed GTK4 focus rings; keep crisp keyboard focus-visible rings. */
        .okp-root button:focus,
        .okp-root menubutton > button:focus,
        .okp-root button.toggle:focus,
        .okp-settings-window button:focus,
        popover.okp-track-popover button:focus,
        popover.okp-browse-popover button:focus {
            outline: none;
        }

        .is-light button:focus-visible,
        .is-light menubutton > button:focus-visible,
        window.okp-settings-window.is-light button:focus-visible,
        .okp-root.is-light .okp-up-next-panel button:focus-visible {
            outline: 2px solid alpha(@okp_light_focus, 0.72);
            outline-offset: 2px;
        }

        .is-dark button:focus-visible,
        .is-dark menubutton > button:focus-visible,
        window.okp-settings-window.is-dark button:focus-visible,
        .okp-root.is-dark .okp-up-next-panel button:focus-visible,
        popover.okp-track-popover.is-cinema button:focus-visible {
            outline: 2px solid alpha(@okp_dark_focus, 0.78);
            outline-offset: 2px;
        }

        /* Slim translucent pill scrollbars without black GTK overshoot glow. */
        .okp-idle-canvas scrollbar,
        .okp-idle-canvas scrollbar trough,
        .okp-lyrics-surface scrollbar,
        .okp-lyrics-surface scrollbar trough,
        .okp-up-next-panel scrollbar,
        .okp-up-next-panel scrollbar trough,
        window.okp-settings-window scrollbar,
        window.okp-settings-window scrollbar trough {
            background: transparent;
            border: none;
            box-shadow: none;
        }

        .okp-idle-canvas scrollbar slider,
        .okp-lyrics-surface scrollbar slider,
        .okp-up-next-panel scrollbar slider,
        window.okp-settings-window scrollbar slider {
            min-width: 5px;
            min-height: 5px;
            border-radius: 999px;
            margin: 2px;
        }

        .okp-idle-canvas.is-light scrollbar slider,
        window.okp-settings-window.is-light scrollbar slider {
            background: alpha(@okp_light_text, 0.22);
        }

        .okp-idle-canvas.is-dark scrollbar slider,
        window.okp-settings-window.is-dark scrollbar slider {
            background: alpha(@okp_dark_text, 0.24);
        }

        .okp-idle-canvas overshoot,
        .okp-lyrics-surface overshoot,
        .okp-up-next-panel overshoot,
        window.okp-settings-window overshoot {
            background: none;
        }

        /* Reset GTK4 default 3px FlowBoxChild padding & focus outline across all shelves/grids. */
        .okp-music-grid-host > flowboxchild,
        .okp-stage-controls > flowboxchild,
        .okp-recents-shelf > flowboxchild,
        .okp-history-cover-grid > flowboxchild {
            padding: 0;
            border: none;
            background: transparent;
            outline: none;
        }

        /* Tabular numerals across dynamic readouts. */
        .okp-recent-time-left,
        .okp-home-hero-meta,
        .okp-home-hero-state,
        .okp-osc-media-meta,
        .okp-karaoke-vocal-value,
        .okp-speed-popover button.okp-track-row,
        .okp-integration-state-pill,
        .okp-about-row-value {
            font-feature-settings: 'tnum';
        }

        /* Clean borderless Home Movie posters (single frame, no double/triple border). */
        .okp-home-movie-poster {
            border-radius: 10px;
            border: 1px solid alpha(@okp_dark_border_subtle, 0.35);
        }
        .is-light .okp-home-movie-poster {
            border-color: alpha(@okp_light_text, 0.10);
            box-shadow: 0 3px 10px alpha(@okp_light_text, 0.10);
        }
        .is-dark .okp-home-movie-poster {
            border-color: alpha(@okp_dark_text, 0.10);
            box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35);
        }
        .okp-home-movie-poster .okp-history-thumbnail-placeholder,
        .okp-home-movie-poster .okp-home-movie-picture {
            border: none;
            border-radius: 0;
        }

        /* Interactive hover/active polish for Home hero & pills. */
        button.okp-home-hero-button,
        button.okp-home-show-all-pill,
        button.okp-return-video-pill,
        button.okp-history-filter-chip,
        button.okp-home-history-heading,
        menubutton.okp-home-hero-circle-button > button,
        .okp-top-nav-icon-button,
        menubutton.okp-browse-menu-button > button {
            transition: background-color 140ms ease, opacity 140ms ease, border-color 140ms ease, color 140ms ease;
        }
        .is-light button.okp-home-hero-button:hover { background: @okp_light_accent_hover; }
        .is-dark button.okp-home-hero-button:hover { background: shade(@okp_dark_accent, 0.90); }
        button.okp-home-hero-button:active { opacity: 0.86; }
        .is-light button.okp-home-show-all-pill:hover,
        .is-light menubutton.okp-home-hero-circle-button > button:hover,
        .is-light button.okp-history-filter-chip:hover:not(.is-selected),
        .is-light button.okp-return-video-pill:hover {
            background: @okp_light_selected;
            color: @okp_light_text;
        }
        .is-dark button.okp-home-show-all-pill:hover,
        .is-dark menubutton.okp-home-hero-circle-button > button:hover,
        .is-dark button.okp-history-filter-chip:hover:not(.is-selected),
        .is-dark button.okp-return-video-pill:hover {
            background: @okp_dark_selected;
            color: @okp_dark_text;
        }

        /* Unified shell popovers (Browse menu, Home info/more, History actions). */
        popover.okp-browse-popover > contents {
            border-radius: 12px;
            padding: 6px;
            box-shadow: 0 12px 32px rgba(0, 0, 0, 0.24);
        }
        .is-light popover.okp-browse-popover > contents {
            background: @okp_light_surface_raised;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text;
        }
        .is-dark popover.okp-browse-popover > contents {
            background: @okp_dark_surface_raised;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        popover.okp-browse-popover separator {
            margin: 4px 6px;
        }
        .is-light popover.okp-browse-popover separator { background: @okp_light_border_subtle; }
        .is-dark popover.okp-browse-popover separator { background: @okp_dark_border_subtle; }
        popover.okp-browse-popover button.okp-history-menu-action {
            background: transparent;
            border: none;
            border-radius: 8px;
            box-shadow: none;
            transition: background-color 120ms ease;
        }
        .is-light popover.okp-browse-popover button.okp-history-menu-action { color: @okp_light_text; }
        .is-dark popover.okp-browse-popover button.okp-history-menu-action { color: @okp_dark_text; }
        .is-light popover.okp-browse-popover button.okp-history-menu-action:hover { background: @okp_light_selected; }
        .is-dark popover.okp-browse-popover button.okp-history-menu-action:hover { background: @okp_dark_selected; }

        /* Dark-mode History Covers/List toggle, divider, private switch & state button. */
        .okp-idle-canvas.is-dark .okp-settings-segmented {
            background: alpha(@okp_dark_text, 0.08);
        }
        .okp-idle-canvas.is-dark button.okp-settings-segment-button {
            color: @okp_dark_text_muted;
        }
        .okp-idle-canvas.is-dark button.okp-settings-segment-button:hover {
            background: alpha(@okp_dark_text, 0.08);
        }
        .okp-idle-canvas.is-dark button.okp-settings-segment-button.is-selected {
            background: @okp_dark_surface_raised;
            color: @okp_dark_text;
            box-shadow: 0 1px 3px rgba(0, 0, 0, 0.35);
        }
        .okp-history-private-label {
            font-size: 12.5px;
            font-weight: 500;
            margin: 0;
        }
        .is-light .okp-history-private-label { color: @okp_light_text_muted; }
        .is-dark .okp-history-private-label { color: @okp_dark_text_muted; }
        switch.okp-history-private-switch {
            min-width: 40px;
            min-height: 22px;
            border-radius: 999px;
            border: none;
            box-shadow: none;
        }
        .is-light switch.okp-history-private-switch { background: alpha(@okp_light_text, 0.16); }
        .is-dark switch.okp-history-private-switch { background: alpha(@okp_dark_text, 0.20); }
        .is-light switch.okp-history-private-switch:checked { background: @okp_light_accent; }
        .is-dark switch.okp-history-private-switch:checked { background: @okp_dark_accent; }
        switch.okp-history-private-switch slider {
            min-width: 18px;
            min-height: 18px;
            margin: 2px;
            border-radius: 999px;
            border: none;
            background: #ffffff;
            box-shadow: 0 1px 2px rgba(0, 0, 0, 0.28);
        }
        .is-light .okp-history-divider { background: @okp_light_border_subtle; }
        .is-dark .okp-history-divider { background: @okp_dark_border_subtle; }
        .is-dark button.okp-history-state-button {
            background: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }

        /* Fallback cinema popover styling for any popover carrying .is-cinema explicitly. */
        popover.okp-track-popover.is-cinema > contents,
        popover.okp-track-popover.is-cinema contents {
            background: @okp_dark_cinema_drawer_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            border-radius: 12px;
            box-shadow: 0 18px 46px rgba(0, 0, 0, 0.56);
            color: #ffffff;
        }
        popover.okp-track-popover.is-cinema .okp-track-popover-content,
        popover.okp-track-popover.is-cinema .okp-track-popover-scroll,
        popover.okp-track-popover.is-cinema .okp-up-next-actions-popover {
            background: transparent;
            border: none;
            color: #ffffff;
        }
        popover.okp-track-popover.is-cinema .okp-track-popover-title,
        popover.okp-track-popover.is-cinema button.okp-track-row,
        popover.okp-track-popover.is-cinema button.okp-up-next-menu-action,
        popover.okp-track-popover.is-cinema button.okp-scribe-row,
        popover.okp-track-popover.is-cinema .okp-subtitle-action-icon {
            color: rgba(255, 255, 255, 0.94);
        }
        popover.okp-track-popover.is-cinema .okp-track-group-title,
        popover.okp-track-popover.is-cinema .okp-track-subgroup-title,
        popover.okp-track-popover.is-cinema .okp-audio-track-detail,
        popover.okp-track-popover.is-cinema .okp-track-empty,
        popover.okp-track-popover.is-cinema .okp-subtitle-preset-status,
        popover.okp-track-popover.is-cinema .okp-quick-preference-footer {
            color: rgba(255, 255, 255, 0.66);
        }
        popover.okp-track-popover.is-cinema button.okp-track-row:hover,
        popover.okp-track-popover.is-cinema button.okp-up-next-menu-action:hover,
        popover.okp-track-popover.is-cinema button.okp-scribe-row:hover {
            background: rgba(255, 255, 255, 0.09);
            color: #ffffff;
        }
        popover.okp-track-popover.is-cinema button.okp-track-row.is-selected {
            background: alpha(@okp_dark_accent, 0.22);
            border-color: alpha(@okp_dark_accent, 0.36);
            color: #ffffff;
        }
        popover.okp-track-popover.is-cinema .okp-track-check,
        popover.okp-track-popover.is-cinema .okp-quick-delay-value,
        popover.okp-track-popover.is-cinema .okp-scribe-icon,
        popover.okp-track-popover.is-cinema .okp-scribe-spinner {
            color: @okp_dark_accent;
        }
        popover.okp-track-popover.is-cinema .okp-subtitle-action-badge {
            background: rgba(255, 255, 255, 0.12);
            color: rgba(255, 255, 255, 0.90);
        }
        popover.okp-track-popover.is-cinema .okp-track-divider {
            background: rgba(255, 255, 255, 0.12);
        }
        popover.okp-track-popover.is-cinema button.okp-quick-style-button,
        popover.okp-track-popover.is-cinema button.okp-quick-delay-button {
            background: rgba(255, 255, 255, 0.09);
            color: rgba(255, 255, 255, 0.94);
        }
        popover.okp-track-popover.is-cinema button.okp-quick-style-button:hover,
        popover.okp-track-popover.is-cinema button.okp-quick-delay-button:hover {
            background: rgba(255, 255, 255, 0.16);
        }

        /* Karaoke vocal slider sits on the always-dark .okp-lyrics-surface, so keep it
           light-on-dark in both shell schemes; extra bottom margin clears the floating OSC. */
        .okp-lyrics-content {
            margin: 48px 20px 120px 20px;
        }
        scale.okp-karaoke-vocal-scale { padding: 4px 0; }
        .okp-root.is-light scale.okp-karaoke-vocal-scale trough,
        .okp-root.is-dark scale.okp-karaoke-vocal-scale trough { min-height: 4px; border: none; border-radius: 999px; background: rgba(255, 255, 255, 0.22); }
        .okp-root.is-light scale.okp-karaoke-vocal-scale highlight { min-height: 4px; border: none; border-radius: 999px; background: @okp_light_accent; }
        .okp-root.is-dark scale.okp-karaoke-vocal-scale highlight { min-height: 4px; border: none; border-radius: 999px; background: @okp_dark_accent; }
        .okp-root.is-light scale.okp-karaoke-vocal-scale slider,
        .okp-root.is-dark scale.okp-karaoke-vocal-scale slider { min-width: 14px; min-height: 14px; margin: -5px; border-radius: 999px; border: none; background: #ffffff; }
        button.okp-lyrics-tool-button:disabled { opacity: 0.36; background: transparent; border-color: transparent; }

        /* Settings shared entries, dropdowns (with styled popovers) & missing dark overrides. */
        entry.okp-settings-entry,
        passwordentry.okp-settings-entry {
            min-height: 32px;
            padding: 0 10px;
            border-radius: 8px;
            font-size: 13px;
            box-shadow: none;
        }
        window.okp-settings-window.is-light entry.okp-settings-entry,
        window.okp-settings-window.is-light passwordentry.okp-settings-entry {
            background: @okp_light_canvas;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text;
        }
        window.okp-settings-window.is-dark entry.okp-settings-entry,
        window.okp-settings-window.is-dark passwordentry.okp-settings-entry {
            background: @okp_dark_canvas;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        window.okp-settings-window.is-light entry.okp-settings-entry:focus-within,
        window.okp-settings-window.is-light passwordentry.okp-settings-entry:focus-within {
            border-color: @okp_light_focus;
        }
        window.okp-settings-window.is-dark entry.okp-settings-entry:focus-within,
        window.okp-settings-window.is-dark passwordentry.okp-settings-entry:focus-within {
            border-color: @okp_dark_focus;
        }
        dropdown.okp-settings-dropdown > button {
            min-height: 32px;
            padding: 0 12px;
            border-radius: 8px;
            font-size: 12.5px;
            font-weight: 500;
            box-shadow: none;
        }
        window.okp-settings-window.is-light dropdown.okp-settings-dropdown > button {
            background: @okp_light_surface_raised;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text;
        }
        window.okp-settings-window.is-dark dropdown.okp-settings-dropdown > button {
            background: @okp_dark_surface_raised;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        dropdown.okp-settings-dropdown popover > contents {
            border-radius: 12px;
            padding: 6px;
            box-shadow: 0 12px 30px rgba(0, 0, 0, 0.25);
        }
        window.okp-settings-window.is-light dropdown.okp-settings-dropdown popover > contents {
            background: @okp_light_surface_raised;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text;
        }
        window.okp-settings-window.is-dark dropdown.okp-settings-dropdown popover > contents {
            background: @okp_dark_surface_raised;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        dropdown.okp-settings-dropdown popover listview > row {
            border-radius: 7px;
            padding: 6px 10px;
        }
        window.okp-settings-window.is-light dropdown.okp-settings-dropdown popover listview > row:selected {
            background: @okp_light_selected;
            color: @okp_light_link;
        }
        window.okp-settings-window.is-dark dropdown.okp-settings-dropdown popover listview > row:selected {
            background: @okp_dark_selected;
            color: @okp_dark_accent;
        }

        window.okp-settings-window.is-dark .okp-about-card,
        window.okp-settings-window.is-dark .okp-update-action-surface {
            background: @okp_dark_surface;
            border-color: @okp_dark_border_subtle;
        }
        window.okp-settings-window.is-dark .okp-settings-button:disabled {
            background: alpha(@okp_dark_text, 0.05);
            border-color: alpha(@okp_dark_text, 0.06);
            color: alpha(@okp_dark_text_muted, 0.45);
        }
        window.okp-settings-window.is-dark button.okp-about-check-button {
            background: @okp_dark_surface_raised;
            border-color: @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        window.okp-settings-window.is-dark button.okp-about-check-button:hover {
            background: @okp_dark_selected;
        }
        window.okp-settings-window.is-dark button.okp-update-primary-button {
            background: @okp_dark_accent;
            border-color: @okp_dark_accent;
            color: @okp_dark_on_accent;
        }
        window.okp-settings-window.is-dark button.okp-screenshot-format-button.is-selected,
        window.okp-settings-window.is-dark button.okp-settings-track-row.is-selected {
            background: @okp_dark_selected;
            color: @okp_dark_accent;
        }
        window.okp-settings-window.is-dark button.okp-shortcut-chip.is-empty,
        window.okp-settings-window.is-dark button.okp-shortcut-chip.is-capturing,
        window.okp-settings-window.is-dark button.okp-shortcut-chip.is-conflict {
            color: @okp_dark_text;
        }
        window.okp-settings-window.is-dark button.okp-shortcut-reset:disabled {
            color: alpha(@okp_dark_text_muted, 0.35);
        }
        window.okp-settings-window.is-dark scale.okp-settings-scale trough {
            background: alpha(@okp_dark_text, 0.16);
        }
        window.okp-settings-window.is-dark .okp-empty-state-icon,
        window.okp-settings-window.is-dark .okp-empty-state-text {
            color: @okp_dark_text_muted;
        }
        window.okp-settings-window.is-dark textview.okp-mpv-conf-editor text selection {
            background: @okp_dark_selected;
            color: @okp_dark_text;
        }
        window.okp-settings-window.is-dark .okp-sub-adjust-label,
        window.okp-settings-window.is-dark .okp-sub-adjust-unit {
            color: @okp_dark_text_muted;
        }
        window.okp-settings-window.is-dark .okp-sub-adjust-entry {
            background: @okp_dark_canvas;
            border-color: @okp_dark_border_subtle;
            color: @okp_dark_text;
        }
        window.okp-settings-window.is-dark .okp-sub-adjust-button {
            background: @okp_dark_surface_raised;
            border-color: @okp_dark_border_subtle;
            color: @okp_dark_text;
        }

        window.okp-settings-window.is-dark entry.okp-settings-search:focus,
        window.okp-settings-window.is-dark entry.okp-settings-search:focus-within {
            outline: none;
            border-color: alpha(@okp_dark_accent, 0.72);
            box-shadow: 0 0 0 2px alpha(@okp_dark_accent, 0.20);
        }

        /* Polish pass: clean fallback icons, single-edge audio cards, softer search focus,
           and matching dark glass capsule behind Video-mode window controls. */
        .is-light .okp-history-thumbnail-icon {
            color: alpha(@okp_light_text_muted, 0.48);
        }

        .is-dark .okp-history-thumbnail-icon {
            color: alpha(@okp_dark_text_muted, 0.45);
        }

        .okp-home-card-thumb .okp-history-thumbnail-placeholder {
            border-radius: 0;
            border: none;
        }

        .is-light entry.okp-history-search:focus-within {
            outline: none;
            border-color: alpha(@okp_light_accent, 0.72);
            box-shadow: 0 0 0 1px alpha(@okp_light_accent, 0.22);
        }

        .is-dark entry.okp-history-search:focus-within {
            outline: none;
            border-color: alpha(@okp_dark_accent, 0.65);
            box-shadow: 0 0 0 1px alpha(@okp_dark_accent, 0.22);
        }

        /* Dark window outline (fixes light blue border leak in dark mode). */
        window.okp-framed-window.is-dark:not(.maximized):not(.fullscreen):not(.tiled):not(.is-tiled) .okp-window-outline {
            border-radius: 14px;
            box-shadow: inset 0 0 0 1px alpha(@okp_dark_border_subtle, 0.85);
        }

        /* Theme-aware status toast, paused cue, and error card in frosted glass. */
        .okp-root.is-dark .okp-status-toast {
            background: @okp_dark_cinema_drawer_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            box-shadow: 0 14px 36px rgba(0, 0, 0, 0.50), inset 0 1px 0 rgba(255, 255, 255, 0.08);
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-paused-cue {
            background: @okp_light_capsule_bg;
            border: 1px solid @okp_light_capsule_border;
            box-shadow: 0 6px 18px rgba(16, 44, 76, 0.14);
            color: @okp_light_text;
        }

        .okp-root.is-dark .okp-paused-cue {
            background: @okp_dark_cinema_capsule_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            color: @okp_dark_text;
        }

        .okp-root.is-light .okp-error-card {
            background: @okp_light_drawer_glass_bg;
            border: 1px solid @okp_light_osc_glass_border;
            box-shadow: 0 20px 52px rgba(16, 44, 76, 0.24), inset 0 1px 0 rgba(255, 255, 255, 0.82);
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-error-card .okp-error-title {
            color: @okp_light_text;
        }

        .okp-root.is-light .okp-error-card .okp-error-body {
            color: @okp_light_text_muted;
        }

        .okp-root.is-dark .okp-error-card {
            background: @okp_dark_cinema_drawer_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            box-shadow: 0 20px 52px rgba(0, 0, 0, 0.58), inset 0 1px 0 rgba(255, 255, 255, 0.08);
            color: @okp_dark_text;
        }

        /* v8 Browse Surfaces unification: flat canvas (removes hero seam), unified rhythm,
           crisp card hairlines/badges, token-driven History page, and dark brand shadow. */
        .okp-idle-canvas.is-light {
            background: @okp_light_canvas;
        }

        .okp-idle-canvas.is-dark {
            background: @okp_dark_canvas;
        }

        .is-dark .okp-brand-tile {
            box-shadow: 0 8px 22px rgba(0, 0, 0, 0.42);
        }

        .okp-root.is-light:not(.has-video-scrim) .okp-player-window-controls button,
        .okp-root.is-light:not(.has-video-scrim) button.okp-player-window-control,
        .okp-root.is-dark:not(.has-video-scrim) .okp-player-window-controls button,
        .okp-root.is-dark:not(.has-video-scrim) button.okp-player-window-control {
            min-width: 28px;
            min-height: 28px;
            border-radius: 8px;
        }

        .okp-welcome-recents .okp-home-history-shelf {
            margin-top: 0;
        }

        .is-light .okp-home-card-thumb {
            border: 1px solid alpha(@okp_light_text, 0.10);
            box-shadow: 0 3px 10px alpha(@okp_light_text, 0.08);
        }

        .is-dark .okp-home-card-thumb {
            border: 1px solid alpha(@okp_dark_text, 0.10);
            box-shadow: 0 4px 14px rgba(0, 0, 0, 0.34);
        }

        .is-light .okp-recent-time-left,
        .is-dark .okp-recent-time-left {
            padding: 2px 7px;
            border-radius: 6px;
            background: rgba(12, 14, 20, 0.80);
            border: 1px solid rgba(255, 255, 255, 0.14);
            color: #ffffff;
            font-size: 11px;
            font-weight: 600;
        }

        .is-light .okp-recent-title {
            font-family: inherit;
            color: @okp_light_text;
        }

        .is-dark .okp-recent-title {
            font-family: inherit;
            color: @okp_dark_text;
        }

        .is-light .okp-recent-location {
            font-family: inherit;
            color: @okp_light_text_muted;
        }

        .is-dark .okp-recent-location {
            font-family: inherit;
            color: @okp_dark_text_muted;
        }

        .is-light .okp-history-page,
        .is-light .okp-history-title,
        .is-light button.okp-history-row,
        .is-light .okp-history-row-title {
            font-family: inherit;
            color: @okp_light_text;
        }

        .is-dark .okp-history-page,
        .is-dark .okp-history-title,
        .is-dark button.okp-history-row,
        .is-dark .okp-history-row-title {
            font-family: inherit;
            color: @okp_dark_text;
        }

        .is-light .okp-history-subtitle,
        .is-light .okp-history-result-caption,
        .is-light .okp-history-bucket,
        .is-light .okp-history-row-location,
        .is-light .okp-history-row-when,
        .is-light .okp-history-progress-label,
        .is-light .okp-history-barely-label {
            font-family: inherit;
            color: @okp_light_text_muted;
        }

        .is-dark .okp-history-subtitle,
        .is-dark .okp-history-result-caption,
        .is-dark .okp-history-bucket,
        .is-dark .okp-history-row-location,
        .is-dark .okp-history-row-when,
        .is-dark .okp-history-progress-label,
        .is-dark .okp-history-barely-label {
            font-family: inherit;
            color: @okp_dark_text_muted;
        }

        .is-light entry.okp-history-search {
            min-height: 32px;
            border-radius: 8px;
            background: @okp_light_surface_raised;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text;
        }

        .is-dark entry.okp-history-search {
            min-height: 32px;
            border-radius: 8px;
            background: @okp_dark_surface_raised;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text;
        }

        .is-light .okp-history-private-banner {
            background: @okp_light_surface;
            border: 1px solid @okp_light_border_subtle;
            color: @okp_light_text_muted;
        }

        .is-dark .okp-history-private-banner {
            background: @okp_dark_surface;
            border: 1px solid @okp_dark_border_subtle;
            color: @okp_dark_text_muted;
        }

        .is-light progressbar.okp-history-thumb-progress progress,
        .is-light progressbar.okp-history-row-progress progress {
            background: @okp_light_accent;
        }

        .is-dark progressbar.okp-history-thumb-progress progress,
        .is-dark progressbar.okp-history-row-progress progress {
            background: @okp_dark_accent;
        }

        .is-light button.okp-history-row:hover {
            background: alpha(@okp_light_text, 0.05);
        }

        .is-dark button.okp-history-row:hover {
            background: alpha(@okp_dark_text, 0.06);
        }

        .is-light menubutton.okp-history-row-actions > button {
            color: @okp_light_text_muted;
            transition: background-color 140ms ease, color 140ms ease;
        }

        .is-dark menubutton.okp-history-row-actions > button {
            color: @okp_dark_text_muted;
            transition: background-color 140ms ease, color 140ms ease;
        }

        .is-light menubutton.okp-history-row-actions > button:hover {
            background: alpha(@okp_light_text, 0.08);
            color: @okp_light_text;
        }

        .is-dark menubutton.okp-history-row-actions > button:hover {
            background: alpha(@okp_dark_text, 0.10);
            color: @okp_dark_text;
        }

        /* v9 unification: architectural idle utility buttons, narrow-hero face protection,
           and Settings StudioSidebar / rounded controls / high-contrast typography & cards. */
        .okp-top-utility-capsule {
            border-radius: 0;
            padding: 0;
            background: transparent;
            border: none;
            box-shadow: none;
        }

        .okp-top-utility-capsule button.okp-top-capsule-button,
        .okp-top-utility-capsule button.toggle.okp-top-capsule-button {
            border-radius: 8px;
        }

        .okp-home-hero.is-narrow-hero .okp-home-hero-title {
            font-size: 25px;
        }

        .is-light .okp-home-hero.is-narrow-hero .okp-home-hero-scrim {
            background: linear-gradient(
                90deg,
                @okp_light_canvas 0%,
                alpha(@okp_light_canvas, 0.94) 30%,
                alpha(@okp_light_canvas, 0.48) 52%,
                alpha(@okp_light_canvas, 0.0) 70%
            );
        }

        .is-dark .okp-home-hero.is-narrow-hero .okp-home-hero-scrim {
            background: linear-gradient(
                90deg,
                @okp_dark_canvas 0%,
                alpha(@okp_dark_canvas, 0.94) 30%,
                alpha(@okp_dark_canvas, 0.48) 52%,
                alpha(@okp_dark_canvas, 0.0) 70%
            );
        }

        /* Settings StudioSidebar: flat modern surface, accent-tinted selected pill. */
        window.okp-settings-window.is-light .okp-settings-rail-frame,
        window.okp-settings-window.is-light .okp-settings-rail {
            background: @okp_light_sidebar_top;
            border-right-color: @okp_light_sidebar_border;
        }

        window.okp-settings-window.is-dark .okp-settings-rail-frame,
        window.okp-settings-window.is-dark .okp-settings-rail {
            background: @okp_dark_sidebar_top;
            border-right-color: @okp_dark_sidebar_border;
        }

        window.okp-settings-window .okp-settings-nav-row,
        window.okp-settings-window .okp-settings-nav-row.is-selected {
            border-radius: 10px;
            font-family: inherit;
        }

        window.okp-settings-window.is-light .okp-settings-nav-row {
            color: @okp_light_sidebar_ink;
        }

        window.okp-settings-window.is-dark .okp-settings-nav-row {
            color: @okp_dark_sidebar_ink;
        }

        window.okp-settings-window.is-light .okp-settings-nav-row.is-selected {
            background: @okp_light_sidebar_active_bg;
            color: @okp_light_link;
            box-shadow: none;
        }

        window.okp-settings-window.is-dark .okp-settings-nav-row.is-selected {
            background: @okp_dark_sidebar_active_bg;
            color: @okp_dark_accent;
        }

        window.okp-settings-window .okp-settings-window-controls {
            margin-right: 8px;
        }

        window.okp-settings-window button.okp-settings-window-control {
            min-width: 28px;
            min-height: 28px;
            margin: 7px 2px;
            padding: 0;
            border-radius: 8px;
        }

        window.okp-settings-window .okp-settings-titlebar-label,
        window.okp-settings-window .okp-info-label,
        window.okp-settings-window .okp-info-value,
        window.okp-settings-window .okp-info-section-title,
        window.okp-settings-window .okp-settings-hint,
        window.okp-settings-window .okp-integration-state-pill {
            font-family: inherit;
        }

        window.okp-settings-window .okp-info-section {
            border-radius: 12px;
        }

        window.okp-settings-window.is-light .okp-info-section {
            background: @okp_light_surface;
            border-color: @okp_light_border_subtle;
        }

        window.okp-settings-window.is-dark .okp-info-section {
            background: @okp_dark_surface;
            border-color: @okp_dark_border_subtle;
        }

        window.okp-settings-window .okp-info-section-title {
            font-size: 12px;
            font-weight: 700;
            letter-spacing: 0.01em;
        }

        window.okp-settings-window.is-light .okp-info-section-title {
            color: @okp_light_text_muted;
        }

        window.okp-settings-window.is-dark .okp-info-section-title {
            color: @okp_dark_text_muted;
        }

        /* Flatten nested preview card inside Appearance section (avoids card-in-card). */
        window.okp-settings-window .okp-info-section .okp-appearance-preview-card {
            padding: 6px 0 4px 0;
            border: none;
            background: transparent;
            box-shadow: none;
        }

        window.okp-settings-window .okp-settings-switch-row:last-child {
            border-bottom: none;
        }

        window.okp-settings-window.is-dark entry.okp-settings-search {
            background: @okp_dark_canvas;
            border-color: @okp_dark_border_subtle;
            color: @okp_dark_text;
        }

        window.okp-settings-window.is-dark entry.okp-settings-search > text {
            color: @okp_dark_text;
        }

        window.okp-settings-window.is-light dropdown.okp-settings-dropdown > button:hover {
            background: @okp_light_selected;
        }

        window.okp-settings-window.is-dark dropdown.okp-settings-dropdown > button:hover {
            background: @okp_dark_selected;
        }

        window.okp-settings-window.is-dark button.okp-settings-switch.is-active .okp-settings-switch-knob {
            background: #ffffff;
            box-shadow: 0 1px 3px rgba(0, 0, 0, 0.45);
        }

        .is-dark switch.okp-history-private-switch:checked slider {
            background: #ffffff;
            box-shadow: 0 1px 3px rgba(0, 0, 0, 0.45);
        }

        .okp-root.is-light.has-video-scrim .okp-player-transient-window-controls {
            margin: 5px 14px 5px 0;
            padding: 2px;
            min-height: 32px;
            border-radius: 10px;
            background: @okp_light_capsule_bg;
            border: 1px solid @okp_light_capsule_border;
            box-shadow: 0 4px 16px rgba(16, 44, 76, 0.16);
        }

        .okp-root.is-dark.has-video-scrim .okp-player-transient-window-controls {
            margin: 5px 14px 5px 0;
            padding: 2px;
            min-height: 32px;
            border-radius: 10px;
            background: @okp_dark_cinema_capsule_bg;
            border: 1px solid @okp_dark_cinema_glass_border;
            box-shadow: 0 4px 16px rgba(0, 0, 0, 0.34);
        }

        .okp-root.has-video-scrim .okp-player-transient-window-controls button,
        .okp-root.has-video-scrim .okp-player-transient-window-controls button.okp-player-window-control {
            min-width: 28px;
            min-height: 28px;
            padding: 0;
            margin: 0 1px;
            border-radius: 7px;
        }
        ";

/// The complete application stylesheet: the colour roles generated from
/// brand/palette.json, followed by the rules that name them.
pub(crate) fn stylesheet() -> String {
    format!(
        "{}{OKP_STYLESHEET}{}{}",
        palette::css_definitions(),
        crate::music_view::MUSIC_CSS,
        crate::jellyfin_view::LIBRARY_CSS
    )
}

/// The complete application stylesheet generated for a specific light/dark palette pair.
pub(crate) fn stylesheet_for_palettes(
    light_palette: okp_core::settings::ResolvedPalette,
    dark_palette: okp_core::settings::ResolvedPalette,
) -> String {
    format!(
        "{}{OKP_STYLESHEET}{}{}",
        palette::css_definitions_for(light_palette, dark_palette),
        crate::music_view::MUSIC_CSS,
        crate::jellyfin_view::LIBRARY_CSS
    )
}

thread_local! {
    static APP_CSS_PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

pub(crate) fn install_css() {
    let Some(display) = gdk::Display::default() else {
        return;
    };

    let provider = gtk::CssProvider::new();
    provider.load_from_data(&stylesheet());
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    APP_CSS_PROVIDER.with(|slot| {
        *slot.borrow_mut() = Some(provider);
    });
}

pub(crate) fn apply_palette_css(appearance: okp_core::settings::ResolvedAppearance) {
    palette::set_active_appearance(appearance);
    let css = stylesheet_for_palettes(appearance.light_palette, appearance.dark_palette);
    APP_CSS_PROVIDER.with(|slot| {
        if let Some(provider) = slot.borrow().as_ref() {
            provider.load_from_data(&css);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{OKP_STYLESHEET, SHELL_CORNER_RADIUS_PX, stylesheet};
    use crate::palette::{self, ROLES, Scheme};
    use std::collections::{HashMap, HashSet};

    /// The mask the native video plane cuts is driven by
    /// `SHELL_CORNER_RADIUS_PX`, while the stylesheet is a static string that
    /// has to state the same number. Pin them together: a radius that
    /// disagrees with the chrome is the very defect #778 reported.
    #[test]
    fn shell_radius_matches_the_stylesheet() {
        let radius = format!("border-radius: {SHELL_CORNER_RADIUS_PX}px;");
        for selector in [
            "window.okp-player-window:not(.maximized):not(.fullscreen),",
            "window.okp-player-window.is-compact-mode,",
        ] {
            let rule_start = OKP_STYLESHEET
                .find(selector)
                .unwrap_or_else(|| panic!("rounded shell selector missing: {selector}"));
            let rule = &OKP_STYLESHEET[rule_start..];
            let rule_end = rule.find('}').expect("rounded shell rule terminator");
            assert!(
                rule[..rule_end].contains(&radius),
                "{selector} must round the shell at {SHELL_CORNER_RADIUS_PX}px"
            );
        }
    }

    #[test]
    fn native_video_compact_mode_keeps_the_parent_surface_transparent() {
        let rule_start = OKP_STYLESHEET
            .find("window.okp-player-window.okp-native-video.is-compact-mode,")
            .expect("native Mini-player transparency selector");
        let rule = &OKP_STYLESHEET[rule_start..];
        let rule_end = rule.find('}').expect("native Mini-player rule terminator");
        let rule = &rule[..rule_end];
        assert!(rule.contains(
            "window.okp-player-window.okp-native-video.is-compact-mode .okp-root.okp-native-video"
        ));
        assert!(rule.contains("background: transparent;"));
    }

    /// Colour names and values declared via `@define-color <name> <value>;`.
    fn defined_colors(css: &str) -> HashMap<String, String> {
        css.lines()
            .filter_map(|line| line.trim().strip_prefix("@define-color "))
            .filter_map(|rest| {
                let (name, value) = rest.split_once(' ')?;
                Some((
                    name.to_owned(),
                    value.trim().trim_end_matches(';').to_owned(),
                ))
            })
            .collect()
    }

    #[test]
    fn every_token_reference_resolves_to_a_definition() {
        let css = stylesheet();
        let defined: HashSet<String> = defined_colors(&css).into_keys().collect();
        assert!(!defined.is_empty(), "stylesheet declares no @okp tokens");

        // A stray `@okp_...` typo makes GTK drop that declaration silently, so a
        // whole surface would lose its colour with no build error. Guard it.
        let mut idx = 0;
        while let Some(pos) = css[idx..].find("@okp_") {
            let start = idx + pos + 1; // skip the leading '@'
            let name: String = css[start..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            assert!(
                defined.contains(&name),
                "stylesheet references undefined token @{name}"
            );
            idx = start + name.len();
        }
    }

    /// The installed stylesheet defines every semantic role of both schemes
    /// with exactly the value brand/palette.json gives it (#791). The file is
    /// read from disk here, independently of the copy palette.rs embeds.
    #[test]
    fn palette_roles_come_from_the_shared_brand_palette() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../brand/palette.json");
        let json = std::fs::read_to_string(&path).expect("brand/palette.json should be readable");
        let file: serde_json::Value =
            serde_json::from_str(&json).expect("brand/palette.json should parse");
        let defined = defined_colors(&stylesheet());

        for scheme in Scheme::ALL {
            for role in ROLES {
                let expected = file[scheme.key()][role]
                    .as_str()
                    .unwrap_or_else(|| panic!("palette lacks {}.{role}", scheme.key()));
                let name = palette::css_color_name(scheme, role);
                let actual = defined
                    .get(&name)
                    .unwrap_or_else(|| panic!("stylesheet does not define @{name}"));
                assert!(
                    actual.eq_ignore_ascii_case(expected),
                    "@{name} is {actual}, brand/palette.json says {expected}"
                );

                let rgb = palette::color(scheme, role);
                let hex = format!("#{:02X}{:02X}{:02X}", rgb.red, rgb.green, rgb.blue);
                assert!(hex.eq_ignore_ascii_case(expected), "{name} drawn as {hex}");
            }
        }
        assert_eq!(
            palette::css_color_name(Scheme::Dark, "surfaceRaised"),
            "okp_dark_surface_raised"
        );
    }

    #[test]
    fn retired_teal_identity_is_gone_and_brand_colours_have_one_source() {
        let css = stylesheet().to_ascii_lowercase();
        // The generic adwaita blue and the retired teal family must not come back.
        for retired in [
            "#0067c0",
            "#28b3aa",
            "#37cfc5",
            "#229a92",
            "#10938a",
            "#0a655f",
            "#0a5f59",
            "#0c7c75",
            "#041110",
            "40, 179, 170",
            "16, 147, 138",
            "10, 101, 95",
        ] {
            assert!(
                !css.contains(retired),
                "retired colour literal `{retired}` found"
            );
        }

        // Palette values reach the rules only through the generated roles, so
        // the static sheet keeps no copy of them. White is exempt: it is also
        // the neutral knob and high-contrast colour, not only a palette role.
        let rules = OKP_STYLESHEET.to_ascii_lowercase();
        for scheme in Scheme::ALL {
            for role in ROLES {
                let rgb = palette::color(scheme, role);
                let hex = format!("#{:02x}{:02x}{:02x}", rgb.red, rgb.green, rgb.blue);
                if hex != "#ffffff" {
                    assert!(
                        !rules.contains(&hex),
                        "{} {role} {hex} copied into the static sheet",
                        scheme.key()
                    );
                }
            }
        }
    }

    #[test]
    fn shell_surface_roles_remain_distinct() {
        let defined = defined_colors(&stylesheet());
        let value = |name: &str| {
            defined
                .get(name)
                .expect("surface token should be defined")
                .clone()
        };
        let video = value("okp_bg");
        assert_ne!(video, value("okp_light_canvas"));
        assert_ne!(video, value("okp_dark_canvas"));
        assert_ne!(value("okp_light_canvas"), value("okp_light_surface"));
        assert_ne!(value("okp_dark_canvas"), value("okp_dark_surface"));
    }

    #[test]
    fn canonical_idle_and_history_geometry_stays_pinned() {
        for geometry in [
            "min-height: 34px;",
            "min-width: 280px;",
            "min-width: 194px;",
            "min-width: 36px;",
            "min-height: 82px;",
            "min-height: 84px;",
            "font-size: 30px;",
            "font-size: 13.5px;",
            "min-width: 64px;",
            "min-height: 36px;",
            "min-height: 4px;",
            "border-radius: 8px;",
        ] {
            assert!(
                OKP_STYLESHEET.contains(geometry),
                "canonical idle/history geometry missing `{geometry}`"
            );
        }
        assert!(OKP_STYLESHEET.contains(".okp-idle-canvas.is-light"));
        assert!(OKP_STYLESHEET.contains(".okp-idle-canvas.is-dark"));
        assert!(OKP_STYLESHEET.contains(".okp-idle-canvas.is-preview-substrate"));
        assert!(OKP_STYLESHEET.contains(".okp-idle-footer"));
        assert!(OKP_STYLESHEET.contains(".okp-history-bucket"));
        assert!(OKP_STYLESHEET.contains("padding: 34px 32px 0;"));
        assert!(OKP_STYLESHEET.contains("margin-top: 20px;"));
        assert!(OKP_STYLESHEET.contains("margin-top: 24px;"));
        assert!(OKP_STYLESHEET.contains("button.okp-recents-history-button"));
        assert!(OKP_STYLESHEET.contains("border-radius: 18px;"));
        assert!(OKP_STYLESHEET.contains(".okp-welcome-action-column"));
        assert!(OKP_STYLESHEET.contains("min-width: 132px;"));
        assert!(OKP_STYLESHEET.contains("padding: 0 12px;"));
        assert!(OKP_STYLESHEET.contains("padding: 0 16px;"));
    }

    #[test]
    fn stylesheet_braces_are_balanced() {
        assert_eq!(
            OKP_STYLESHEET.matches('{').count(),
            OKP_STYLESHEET.matches('}').count(),
            "unbalanced CSS braces in the stylesheet"
        );
    }

    #[test]
    fn playback_chrome_keeps_the_canonical_redlines() {
        for required in [
            "min-height: 42px;",
            "min-width: 32px;",
            "border-radius: 14px;",
            "background: rgba(22, 22, 25, 0.50);",
            "background: rgba(22, 22, 25, 0.60);",
            "transform: translate(0, -10px);",
            "transform: translate(0, 16px);",
            "transition: opacity 180ms ease, transform 200ms ease;",
            "min-width: 54px;",
            "min-width: 62px;",
            "min-height: 20px;",
            ".okp-timeline-rail",
            ".okp-paused-cue",
            ".okp-error-card",
        ] {
            assert!(
                OKP_STYLESHEET.contains(required),
                "missing canonical playback chrome redline `{required}`"
            );
        }
        assert!(
            !OKP_STYLESHEET.contains("okp-control-separator"),
            "the unified OSC must not regress to separated toolbar islands"
        );
        // The 7px/14px OSC pill inset moved out of CSS and into the adaptive
        // OscBar's own allocation (issue #328); the canonical redline lives
        // there now so the geometry is unchanged.
        let osc_bar = include_str!("osc_bar.rs");
        assert!(osc_bar.contains("pub(crate) const PAD_HORIZONTAL: i32 = 14;"));
        assert!(osc_bar.contains("pub(crate) const PAD_VERTICAL: i32 = 7;"));
    }
}

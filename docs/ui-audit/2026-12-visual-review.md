# OK Player · Visual review

**B is the preferred Welcome layout for a wide Mac window.** The most recent video gets a large still on the left, with its title and remaining time underneath. Up to two other videos sit on the right. Keep Open File and Open URL side by side below them. The existing #809 changes correspond to A.

| Before · S01 on macOS | Concept B · latest first |
|:---|:---|
| [![Three equal music clips with clipped names above a large gap](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg)](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg) | [![One film on the left, two recent videos on the right and a single line of actions](../visuals/ui-audit-2026-12/concepts/welcome-film.jpg)](../visuals/ui-audit-2026-12/concepts/welcome-film.jpg) |

The first study uses sample films. [Compare all three layouts with the original music clips](#same-clips) to judge the layout with the artwork held constant.

[Welcome](#same-clips) · [Subtitles](#subtitles) · [Chapters](#chapters) · [Open failure](#failure) · [Appearance](#appearance) · [Small window](#small-window) · [Video details](#details) · [Full audit and implementation plan](2026-12-ui-ux-audit.md)

The left column contains existing screenshots. On the right are static design studies, including one reconstruction from code. Select an image to see it at full size. The studies use sample metadata and approximate native type and symbols. Only the changes explicitly listed for #808, #809 and #810 are in those Mac branches. No installed build or release is implied here.

<a id="same-clips"></a>
## Three ways to resume on macOS

### A · Keep the existing shelf

| S01 · original 960 × 580 window | A · reconstructed from #809 |
|:---|:---|
| [![The top of the window contains the cards and controls](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg)](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg) | [![The heading stays put while the cards and aligned controls move down](../visuals/ui-audit-2026-12/concepts/welcome-pr.jpg)](../visuals/ui-audit-2026-12/concepts/welcome-pr.jpg) |

| Detail | Before | #809 |
|---|---|---|
| Title space | One line | Two lines of 13 pt, with full title in help |
| File and link buttons | 28 pt each | 32 pt each |
| Combined height including gap | 64 pt | 72 pt, matching the drop target |
| Shelf position | Just under the heading, roughly 180 px unused above the footer in S01 | Centred between the heading and footer when space allows |

The study uses sample local source labels and expanded titles. The original web source formatter still applies in #809. The separate proposal to show a provider instead of path fragments is [X-WEL-01](2026-12-ui-ux-audit.md#x-wel-01). A short window still needs reachable controls. See [MS1](2026-12-ui-ux-audit.md#ms1) for the test plan.

<a id="welcome-b"></a>
### B · Give the latest item priority

| S01 · three music clips | B · same three clips |
|:---|:---|
| [![Equal thumbnails above stacked open actions](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg)](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg) | [![The last Queen clip is largest, with two alternatives on the right](../visuals/ui-audit-2026-12/concepts/welcome-hero.jpg)](../visuals/ui-audit-2026-12/concepts/welcome-hero.jpg) |

Use the still as the resume target. A named History link replaces the arrow and the duplicate footer entry. Make the whole free area accept drops and show a boundary while dragging. Break out the artist only when reliable metadata exists. Preserve the full title otherwise. The small source poster looks soft at this size. A native version needs a larger frame or a smaller layout.

Check B with one, two and three videos, missing artwork and keyboard navigation. At 440 × 280 pt, keep both opening actions reachable even when the two columns no longer fit.

### C · Give all three items equal space

| S01 · three music clips | C · same three clips in Dark |
|:---|:---|
| [![The History arrow and wide drop box compete with the artwork](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg)](../codex-tasks/ui-ux-audit/screens/01-macos-welcome-continue-watching-light.jpg) | [![Three equal thumbnails, remaining time below each and a single action row](../visuals/ui-audit-2026-12/concepts/welcome-equal.jpg)](../visuals/ui-audit-2026-12/concepts/welcome-equal.jpg) |

A wider row makes comparison easier and avoids enlarging a single weak poster. The dark example illustrates a theme choice. Both B and C should work in either appearance. Both layouts go beyond [MAC-WEL-03](2026-12-ui-ux-audit.md#mac-wel-03) in #809.

<a id="subtitles"></a>
## macOS · Subtitles

| S10 · end of the line covered | Concept · Dark appearance |
|:---|:---|
| [![The bright panel covers the subtitle and cuts off a secondary row](../codex-tasks/ui-ux-audit/screens/10-macos-player-subtitles-popover.jpg)](../codex-tasks/ui-ux-audit/screens/10-macos-player-subtitles-popover.jpg) | [![A checked English track, secondary control, delay and size in one dark panel](../visuals/ui-audit-2026-12/concepts/subtitles.jpg)](../visuals/ui-audit-2026-12/concepts/subtitles.jpg) |

**In #810** the list opens on the selected track, fits complete rows, reserves a 16 pt overflow hint and keeps a 4 pt gap above the transport. Arrows, Return, Tab and Escape work in the panel. See [MP5](2026-12-ui-ux-audit.md#mp5).

**Proposed next** · Follow the app theme, lead with readable language names and keep secondary selection, delay and size together. Retain forced, SDH and source distinctions whenever they distinguish tracks. The illustrated line is shorter than S10. Repeat the original long right-to-left line and a two-line cue on a native build to assess overlap. See [MAC-TRK-04](2026-12-ui-ux-audit.md#mac-trk-04).

<a id="chapters"></a>
## macOS · Chapters

| S03 · 21 repeated placeholders | Concept · a film with frames |
|:---|:---|
| [![The same missing-image glyph fills the chapter column](../codex-tasks/ui-ux-audit/screens/03-macos-fullscreen-chapters-placeholders.jpg)](../codex-tasks/ui-ux-audit/screens/03-macos-fullscreen-chapters-placeholders.jpg) | [![Distinct coastal scenes and readable times with a single current chapter highlighted](../visuals/ui-audit-2026-12/concepts/chapters.jpg)](../visuals/ui-audit-2026-12/concepts/chapters.jpg) |

Keep Chapters and Up Next in one panel. Real, untinted frames make a scene recognisable. In a source without frames like S03, remove the empty image column. Let titles wrap to two lines beside tabular times. [S02](../codex-tasks/ui-ux-audit/screens/02-macos-player-chapters-panel-thumbnails.jpg) shows the existing case with frames. The film and controls in the illustration are examples. The scope here is the chapter panel. Extraction for web media belongs to #1129. See [MAC-CHP-03](2026-12-ui-ux-audit.md#mac-chp-03).

<a id="failure"></a>
## macOS · Open failure

| S06 · unresolved link | Concept · shorter recovery message |
|:---|:---|
| [![Untitled media and active-looking Play below a link failure](../codex-tasks/ui-ux-audit/screens/06-macos-error-playback-failed-light.jpg)](../codex-tasks/ui-ux-audit/screens/06-macos-error-playback-failed-light.jpg) | [![OK Player above a short retry message and unavailable playback controls](../visuals/ui-audit-2026-12/concepts/error.png)](../visuals/ui-audit-2026-12/concepts/error.png) |

**In #808** an unnamed web item uses the application name. A failed open clears both time fields to `--:--` and disables Play and seeking. A real buffer stall keeps valid time. See [MS6](2026-12-ui-ux-audit.md#ms6).

**Proposed next** · Give a verified reason in ordinary language. If there is no reliable diagnosis, offer Retry and Open another. Put sanitised technical information behind Copy details. This card redesign belongs to [MAC-STA-02](2026-12-ui-ux-audit.md#mac-sta-02) and [X-ERR-01](2026-12-ui-ux-audit.md#x-err-01).

<a id="appearance"></a>
## macOS · Appearance

| S08 · four read-only values | Concept · preview each theme |
|:---|:---|
| [![The theme row offers only Light and Auto](../codex-tasks/ui-ux-audit/screens/08-macos-settings-appearance-light.jpg)](../codex-tasks/ui-ux-audit/screens/08-macos-settings-appearance-light.jpg) | [![Light, Dark and Auto previews above a single segmented selector](../visuals/ui-audit-2026-12/concepts/appearance.png)](../visuals/ui-audit-2026-12/concepts/appearance.png) |

Use the space to show what the three choices mean. Keep one selector, preserve the accent and explain that video controls stay dark. This study uses a shorter window. Saving explicit Dark requires the shared session change in [X-SET-01](2026-12-ui-ux-audit.md#x-set-01) before [MS21](2026-12-ui-ux-audit.md#ms21).

<a id="small-window"></a>
## Linux · Opening at 320 × 180

| GTK capture · minimum window | Concept · same logical size |
|:---|:---|
| [![The heading is cut off before either open button is visible](../visuals/ui-audit-2026-12/before/linux/welcome-floor-light.png)](../visuals/ui-audit-2026-12/before/linux/welcome-floor-light.png) | [![Both opening actions and one recent film fit above the footer](../visuals/ui-audit-2026-12/concepts/compact.png)](../visuals/ui-audit-2026-12/concepts/compact.png) |

Place both 32 px actions before recent items at minimum height. The last video stays available when it fits. Check keyboard access to both actions without scrolling at 320 × 180 and 480 × 540. See [LS16](2026-12-ui-ux-audit.md#ls16).

<a id="details"></a>
## Linux · Video details

| GTK capture · stream without metadata | Concept · web item with metadata |
|:---|:---|
| [![Streams and statistics with an unknown container](../visuals/ui-audit-2026-12/before/linux/media-missing-dark.png)](../visuals/ui-audit-2026-12/before/linux/media-missing-dark.png) | [![Optional Details tab with film, channel, date, duration, description and a source link](../visuals/ui-audit-2026-12/concepts/details.png)](../visuals/ui-audit-2026-12/concepts/details.png) |

The two views use different items. For a stream with no details, retain the existing technical tabs. For an item with public metadata, surface the description and a verified public page link. The sample film, channel and date illustrate available fields. Keep signed playback addresses out of this view. This is the #1128 design proposal in [X-VID-01](2026-12-ui-ux-audit.md#x-vid-01) and [LNX-VID-01](2026-12-ui-ux-audit.md#lnx-vid-01).

### Evidence

[Supplied screenshots](../codex-tasks/ui-ux-audit/screens/) · [Linux captures](../visuals/ui-audit-2026-12/before/linux/) · [Capture inventory](2026-12-ui-ux-audit.md#capture-inventory) · [Implementation plan](2026-12-ui-ux-audit.md#implementation-plan)

The Linux examples are headless GTK captures with test data. The macOS originals have no recorded revision. Visual verification pending on macOS for the three implementation PRs. Recreate the original cases in matching window sizes when native screenshots are available.

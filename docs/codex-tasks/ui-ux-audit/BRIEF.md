# OK Player UI/UX audit: owner brief

Read this before the steps in `TASK.md`. It holds what the repository does not record: current brand decisions, the owner's complaints, and which areas other developers are editing this week. Repository paths are relative to the repo root on branch `codex/ui-ux-base`.

## 1. Product and direction

- OK Player is "the most elegant media player": a pure player over libmpv with no media library, native on each platform. A shared Rust core (`rust/crates/okp-core`, `rust/crates/okp-session`) decides; each shell only renders what the session reports.
- Pillars, ranked; a lower number wins a conflict: (1) most elegant design, (2) best subtitle UX, (3) chapters with thumbnail previews, (4) convenient screenshots and precise frame/second navigation.
- Simplicity over feature density. The main surface shows only core controls; advanced options stay tucked away. "Refined > feature-dense. Calm > busy. Motion that explains > motion that decorates." (`docs/OK-Player-PRD.md`, around line 710).
- Platform priority now: **macOS first, then Linux.** Windows (`src/OkPlayer.*`) has been parked since November: leave it unless a token change is trivially shared.
- **Linux is the reference for behaviour and composition.** The macOS app was rebuilt in Swift/AppKit to look and behave like the Linux app while keeping native macOS conventions: traffic lights, native menus and dialogs, system appearance, VoiceOver. A Linux *defect* is not a reference.
- Quality benchmarks: IINA first; Elmedia Player, Paste, CleanMyMac and Bartender for feel; QuickTime Player for Mac window chrome and smoothness; the YouTube web player for how fast a video should appear.

## 2. Brand (current, supersedes older docs)

- Name: **OK Player** (two words). Linux app id `com.befeast.okplayer`; macOS bundle id `uk.oklabs.ok-player`. It belongs to the BeFeast family of apps. The family shares **colour only**: no shared logo, typeface or component library is required.
- **Colour source of truth: `brand/palette.json`** (16 roles, light and dark). Edit tokens there, never in generated output:
  - macOS: `scripts/generate-macos-palette.py` writes the git-ignored `macos/Sources/OKPlayerShell/Generated/Palette.swift`; use `PaletteRole` via `macos/Sources/OKPlayerShell/PlayerPalette.swift`.
  - Linux: `rust/crates/okp-linux-gtk/src/palette.rs` emits `@define-color okp_<scheme>_<role>` into the stylesheet in `rust/crates/okp-linux-gtk/src/css.rs`. A test forbids copying palette hex values into the static sheet.
- Key values: accent cobalt `#2563EB` (both schemes, filled actions with white text); navy `#163065` (dark `selected`, dark surfaces); cyan `#38BDF8` (dark `focus`, `link` and `info` only); light canvas `#F2F6FC`, light text `#102344`; dark canvas `#060F25`, dark surface `#091633`.
- Usage rules: navy belongs to dark surfaces, while light mode uses the pale canvas and white surfaces. Separate functional borders from decorative separators. **Chrome never tints video, thumbnails or subtitles.** Keep the user's theme choice and custom accent.
- **Current mark:** `brand/ok-player-mark.svg`, a cobalt play triangle (gradient `#2563EB` → `#173D92`) with five fading bars on its left. The macOS icon is generated from it (`scripts/generate-macos-icon.py` → `macos/Resources/OKPlayer.icns`, `WelcomeIcon.png`); see `screens/brand-macos-app-icon-512.png`. The owner accepted it on 2026-12-04.
- **Superseded:** the old white "O|▶" glyph on a **teal** tile (`#15A89D` → `#0A655F`), and every "teal accent" statement. Teal remains in `rust/packaging/linux/com.befeast.okplayer.svg` and `rust/packaging/linux/icons/hicolor/*`, `rust/crates/okp-linux-gtk/src/branding.rs`, the Windows XAML, and the docs `docs/claude-design-prompt-volume.md`, `docs/claude-design-prompt-compact-modes.md`, `docs/site/index.html`, `docs/visuals/issue-261/`. Finishing this migration on Linux is a candidate plan item that needs its own owner approval (it touches packaging); whether the small O|▶ title-bar glyph stays is undecided, so propose it rather than doing it.
- **Ignore the PRD's Windows-only typography and icon rules** (Segoe UI Variable, Fluent icons, "no SF Symbols") for macOS and Linux. On macOS use the system font and SF Symbols. On Linux the stylesheet on this branch still names Windows fonts (`'Segoe UI Variable Text'`, `'Cascadia Code'`), so text falls back to whatever `sans-serif` resolves to, and the chrome icons are renamed Adwaita artwork. **Open pull request #1138 (in the project's main tracker) already replaces both:** Lucide chrome icons and a Noto Sans / JetBrains Mono font stack for Linux. Do not propose those again; after #1138 merges, the Linux screens will look different from the "before" captures, so judge layout, hierarchy and states rather than glyph shapes and font rendering on Linux.
- Over-video chrome is the same in both themes: a dark pill `#161619` at 50 % with a white hairline at 12 %, radius 14, bottom scrim to 48 % black, played timeline `#2563EB`. Track popovers are light in both themes today. This is a *current state*, not a sacred rule: if the audit finds the light popovers and the light Up Next panel over dark video wrong, say so.
- Motion: 120–200 ms for most transitions, 80–120 ms for hover/press, up to 250 ms for large reveals, ease `cubic-bezier(0.25, 0.1, 0.25, 1)`. Never animate the video frame or the response to a seek. Honour Reduce Motion everywhere. Tabular figures for every timecode.
- Tone of UI text: short, plain sentence case, the user's words rather than engine words. No written voice guide exists; propose one if useful.

## 3. Fixed interaction decisions (do not change without saying so in the audit)

- OSC Previous/Next move by **chapter**; file navigation lives in Up Next, the overflow menu and PageUp/PageDown.
- Chapters and Up Next share one right-hand panel with a segmented header. Auto-advance is on by default.
- OSC auto-hides after 2.5 s while playing only. Toasts use one slot and the newest replaces the previous.
- No waveform or audio-reactive visuals, ever. No heavy glass or frosted blur, no badges, counters, ads or decorative chrome. Single accent colour.
- The Mac window has no title strip: title and controls overlay the top edge and hide with the OSC. The Mac window drags from any empty area, as on Linux.

## 4. What the owner has complained about (last four weeks)

These are the problems the owner actually hit. The fixes for items marked *(in flight)* are being made by other developers right now: audit them, but do not edit the listed files.

1. **Silent waits.** A YouTube link opened with 44 s of nothing on screen, then 3 minutes for an already-watched video. *(In flight: a progress overlay with phases, elapsed time and Cancel, plus a much faster start path.)* What stays open for you: consistency of loading/buffering/error states across surfaces, and copy.
2. **The first click is dropped.** The Settings gear on Welcome worked only on the 2nd or 3rd click; Settings/About did not open on the first try; clicking the volume percentage placed a caret instead of selecting. *(The gear fix is in flight.)* Look for the same class of defect elsewhere: hit targets that are too small, hidden views stealing the mouse, controls that are not keyboard-reachable.
3. **Placeholders where real content belongs.** Every chapter row of a YouTube video shows the same grey placeholder (`screens/03-macos-fullscreen-chapters-placeholders.jpg`); posters were missing on Welcome; untitled tracks. Chapter thumbnails for URL sources are a separate task (#1129); video details (#1128) too.
4. **Too little information about the video.** He wants the description and a clickable link to the source page for YouTube, Facebook and Instagram videos: "be creative with data and UI/UX". This is task #1128: in the audit, *propose* the design (where it lives, what it shows) but do not implement it.
5. **Engine words shown to the user**, or an error card that names the wrong cause ("Update yt-dlp" when the real cause was a sign-in demand, "Untitled media" in the title bar behind the card, "No playable video found" for a rights-blocked video).
6. **Drift between macOS and the Linux reference**, and from the brand, in small interactions and appearance (see `screens/`).
7. Before the Mac UI was rebuilt, the owner found it unfinished and generic-looking. Anything that still feels generic is below the bar.

How the owner accepts UI work: real screenshots of every visible state before and after; numbers in a table ("was → now") when something is measurable; a regression test that fails with the fix reverted; anything a robot cannot observe (sound, a physical click on his Mac) listed as unverified.

## 5. Screenshots in `docs/codex-tasks/ui-ux-audit/screens/` (current builds, December 2026 unless noted)

Videos visible in frames are public YouTube content or test patterns; they are not part of the UI.

| File | Platform | What to notice |
|---|---|---|
| `screens/01-macos-welcome-continue-watching-light.jpg` | macOS | Content crowds the top half and the bottom ~40 % is empty; two narrow stacked buttons sit beside a much wider dashed drop zone of a different height; titles truncate mid-word; the source line reads "https: › www.youtube.com"; the footer mixes "History", a tiny centred "Recording history" and a 24-pt gear. |
| `screens/02-macos-player-chapters-panel-thumbnails.jpg` | macOS | An opaque light panel over dark video ends far above the OSC with an empty tail; ellipsised titles; low-contrast timestamps; the window title is drawn on bright video without a scrim; chapter ticks on the seek bar are barely visible; 12 unlabelled OSC icons in one row. |
| `screens/03-macos-fullscreen-chapters-placeholders.jpg` | macOS | 21 chapters, all with the same grey placeholder; the panel is flush to the screen edge; the selected row signals state three ways at once (bar, tint, bold blue). |
| `screens/04-macos-fullscreen-audio-popover-empty.jpg` | macOS | A white popover over dark transport says only "No audio tracks", with no explanation or action, oversized for one line. |
| `screens/05-macos-fullscreen-loading-resolving.jpg` | macOS | Full-screen light canvas behind a dark OSC; the only content is a small pill with a middle-truncated URL; the OSC shows a stale "09:37" beside "--:--"; no cancel. (Older build: the new progress overlay is in flight.) |
| `screens/06-macos-error-playback-failed-light.jpg` | macOS | Error card: "Untitled media" title; tool name in copy; monospace URL; the transport bar under it still looks active. |
| `screens/07-macos-settings-updates-ready-light.jpg` | macOS | Updates pane is a plain label/value table with the raw feed URL; "Update ready" is bold body text without status colour; the primary action "Restart Now" is a default grey button in the last row; small native segmented controls unlike Appearance. |
| `screens/08-macos-settings-appearance-light.jpg` | macOS | Four of five rows are read-only monospace values that look like settings; Theme offers only Light and Auto (no Dark); mostly empty pane; sidebar glyphs mix outline and filled. |
| `screens/09-macos-settings-about-light.jpg` | macOS | Dense diagnostic cards; "Channel" and "Update channel" both read Beta; "Copy diagnostics" is a grey button beside text links. |
| `screens/10-macos-player-subtitles-popover.jpg` | macOS | Popover clipped at the bottom ("SECONDARY" cut off, no scroll hint); track labels are codes ("Forced · RUS · SRT"); popover overlaps the OSC. |
| `screens/11-macos-history-dark.jpg` | macOS | "kept forever" repeated; back affordance twice; generic play placeholders; the Private session toggle floats opposite the title. |
| `screens/12-macos-audio-view-karaoke-dark.jpg` | macOS | The audio transport differs from the video OSC (round blue pause, separate volume row); mixed tab casing ("Karaoke" vs "LYRICS"). |
| `screens/13-linux-player-up-next-panel.jpg` | Linux | Larger type and taller rows than macOS; the Now Playing card repeats the NOW row below it; the icon column shifts between badge rows and numbered rows; only 7 of 5000 items fit; Linux OSC icons differ from macOS. |
| `screens/14-linux-settings-video-light.jpg` | Linux | Each slider takes two lines plus a tall Reset button; an "On" badge duplicates the switch; "Automatic" looks clickable but is read-only; the folder path is truncated. |
| `screens/15-linux-media-information-dark.jpg`, `screens/16-linux-media-information-light.jpg` | Linux (two different test files, so not a strict light/dark pair) | The AUDIO card is cut off by the sticky footer; the footer spends its width on a file path; heading colour differs between themes; "Mastering display" wraps and breaks the grid. |
| `screens/18-linux-player-subtitles-popover-dark.jpg` | Linux, November build | A light popover in the dark theme; two disabled "SOON" rows take prime space; clipped hint text. |
| `screens/brand-macos-app-icon-512.jpg` | macOS | The accepted app icon. |

There is no file `17` (removed: that surface is being reworked by someone else). Build SHAs of the captures are not recorded; treat them as "December 2026 builds". No current screenshot exists for: Open URL dialog, macOS Up Next, macOS Media Information, most macOS Settings tabs, any current macOS dark Settings, Linux error/loading states, Linux dark theme of most screens, the More/speed/volume menus. Capture them yourself where you can (section 7).

## 6. Areas other developers are editing this week (do not modify)

**Never in this work** (playback/open path, extractor, engine, updater, signing, release, CI):
- `rust/crates/okp-mpv/**`, `rust/crates/okp-session/**`, `rust/crates/okp-ffi/**`, `rust/Cargo.toml`, `rust/Cargo.lock`, `macos/Package.swift`, `macos/Info.plist`
- in `rust/crates/okp-core/src/`: `url_resolver.rs`, `url_start.rs`, `url_poster.rs`, `managed_tools.rs`, `youtube_access.rs`, `youtube_access_tests.rs`, `youtube_open.rs`, `network_media.rs`, `playback_failure.rs`, `replay_cache.rs`, `lib.rs`, `signed_update_state.rs`, `signed_update_state/**`, `signed_updates.rs`, `update_lifecycle.rs`, `update_selection.rs`, `velopack_artifacts.rs`, `release_preparation.rs`, `bin/updater/**`
- in `rust/crates/okp-linux-gtk/src/`: `signed_appimage.rs`, `updates.rs`, `mpv_bridge.rs`, `playback.rs`, `playlist_ops.rs`, `replay_cache.rs`
- in `macos/Sources/OKPlayerShell/`: `Open/**`, `YouTube/**`, `Settings/PlayerUpdates.swift`, `Settings/UpdateProtocol.swift`, `Settings/YouTubeAccountPane.swift`, `SessionClient.swift`, `SessionProtocol.swift`, `VideoView.swift`, `Player.swift`
- `src/OkPlayer.App/Services/UpdateService.cs`, `src/OkPlayer.Core/UpdateFeed.cs`, `UpdateLifecycle.cs`, `WindowsCandidateRelease.cs`
- `.forgejo/workflows/**`, `.github/workflows/**`, `installer/**`, `browser-extension/**`, `docs/session-abi.md`, `docs/update-feed.md`
- `scripts/**`, except that you may **add** new files under `scripts/` for screenshot capture (do not edit existing scripts).

**Temporarily (open pull requests this week):**
- `macos/Sources/OKPlayerShell/Status/**` (loading/progress overlay)
- `macos/Sources/OKPlayerShell/History/HistoryFooter.swift`, `History/HistoryIntegration.swift` (gear, first click)
- `macos/Sources/OKPlayerShell/Feedback/**`; `rust/crates/okp-core/src/feedback.rs`, `player_commands.rs`, `shortcuts.rs`; `rust/crates/okp-linux-gtk/src/feedback.rs`, `keyboard.rs` (in-app feedback)
- `macos/Sources/OKPlayerShell/UpNext/ChaptersPane.swift`, `UpNext/ChaptersProtocol.swift`, `UpNext/BookmarkThumbnails.swift`, `MediaInformation/**` (reserved for #1129 chapter thumbnails and #1128 video details)
- `macos/Sources/OKPlayerShell/Verification/HistoryVerification.swift`, `Verification/OpenUrlVerification.swift`; `macos/Tests/OKPlayerShellTests/StatusOverlayTests.swift`, `StatusProtocolTests.swift`, `PlayerCommandsTests.swift`
- `rust/crates/okp-linux-gtk/src/main.rs`, `tests.rs`, `thumbnails.rs`, `track_popovers.rs`, `settings_pages.rs`, `settings_window.rs`, `history.rs`, `media_info.rs`
- `macos/README.md`
- `rust/crates/okp-linux-gtk/src/css.rs`, `controls.rs`, `chrome_icons.rs`, `rust/crates/okp-linux-gtk/icons/**`, `THIRD-PARTY-NOTICES.md` (#1138: Linux icons and fonts)

If the best fix for an audit item sits in one of these files, write it into the audit as a recommendation for the file's owner instead of editing.

**Free to change** (no open work): `macos/Sources/OKPlayerShell/{About,Compact,Context,Export,Karaoke,Lyrics,Menu,SaveVideo,Screenshots,Tracks,Window,OSC}/**`, other `Settings/**` panes, `UpNext/**` outside the chapter files, `History/` files other than the two above, `PlayerPalette.swift`, `BrandIcon.swift`, `SmokeSnapshots.swift`, `macos/Resources/**`; `rust/crates/okp-linux-gtk/src/{dialogs,panels,presentation,window,history_view,history_actions,lyrics,about,branding,palette,compact_mode,osc_bar,up_next_view,integration}.rs`; `brand/**`; `rust/packaging/linux/**` icons; `docs/**` other than the two contract docs above.

## 7. Seeing the app on Linux (headless)

Two ready scripts sit next to this file; they were run once in a clean `ubuntu:24.04` container before this task was written:

- `docs/codex-tasks/ui-ux-audit/setup.sh` installs the packages and Rust 1.98.1, fetches crates and builds `okp-linux-gtk` (needs network).
- `docs/codex-tasks/ui-ux-audit/capture.sh OUT_DIR [SCENE...]` captures windows headless, each scene in its own X server and empty profile; `--list` prints the scenes (Welcome empty/with history, History, History empty, Up Next, empty Chapters, Media Information, every Settings page, each in light and dark). You may extend it with more scenes.

What the scripts rely on, if you need to go further:

- Check first: `pkg-config --modversion gtk4` (needs at least 4.10), `rustc --version`, and whether `magick` or `import` exists. Start with one scene in each theme before capturing everything.
- Startup hooks open a surface directly, for example `OKP_OPEN_SETTINGS_ON_STARTUP=1 OKP_OPEN_SETTINGS_PAGE_ON_STARTUP=appearance OKP_SETTINGS_COLOR_SCHEME=dark`, `OKP_OPEN_HISTORY_ON_STARTUP=1 OKP_HISTORY_STATE=empty`, `OKP_OPEN_SIDE_PANEL_ON_STARTUP=up-next`, `OKP_OPEN_MEDIA_INFO_ON_STARTUP=1`, `OKP_OPEN_MORE_POPOVER_ON_STARTUP=1`, `OKP_VOLUME_PREVIEW`, `OKP_IDLE_THEME=dark` (idle canvas theme). `OKP_PLAYBACK_FRAME_PREVIEW=bright|light|dark` only substitutes a test video background; it does not set the app theme. Add `OKP_SKIP_UPDATE_CHECK=1 OKP_DISABLE_MPRIS=1`, and `GDK_BACKEND=x11 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GTK_USE_PORTAL=0 NO_AT_BRIDGE=1`. Read the exact names in `rust/crates/okp-linux-gtk/src/window.rs` (`OKP_` lookups between roughly lines 150 and 730) and in the existing `scripts/smoke-linux-*.sh`; Open URL has `scripts/smoke-linux-open-url-session.sh`. There is no hook for the loading state or the error card. Label every capture as fixture/preview or live playback.
- **The smoke scripts empty their output directory on every run** (for example `scripts/smoke-linux-settings.sh`). Give every scene/page/theme its own temporary `OUT_DIR` and its own `XDG_*_HOME` profile, then copy the result out.
- A media fixture: `tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv`.
- Geometry: with `OKP_DEBUG_INTERACTIONS=1` the app prints `interaction: …` rectangles on stderr (`rust/crates/okp-linux-gtk/src/geometry_diagnostics.rs`). Assert layout from these, never from pixel brightness.

**macOS cannot be built in a Linux container.** For a pull request that touches `macos/**` or `brand/**`, the GitHub workflow `.github/workflows/macos-player-preview.yml` builds the Mac app and uploads light/dark window snapshots of six fixed scenes (`first-run`, `welcome`, `history`, `status`, `window`, `playing`) from `macos/Sources/OKPlayerShell/SmokeSnapshots.swift`. Use that artifact (same head SHA) only for the surfaces it actually shows. For any other macOS surface write "visual verification pending on macOS". Do not edit the workflow or add capture calls in protected files.

## 8. Repository rules that apply to you

- Read `AGENTS.md` at the repo root: the Definition of done (a regression test that fails without the change, behavioural tests only, no new `include_str!`-and-`contains` tests, no bare `TODO`/`FIXME`), the PR template `.github/pull_request_template.md`, and public-repo hygiene (no hostnames, machine paths or secrets).
- Gates the PR must pass (run them from the repo root before opening the PR): `python3 scripts/check-unfinished-work.py --root . --title-file <file with PR title> --body-file <file with PR body>` and `python3 scripts/check-source-grep-tests.py --root . --base-ref <SHA of the PR base> --require-base-ref`. No `WIP`/`Draft` title prefix, a real body, no bare `TODO`/`FIXME`. Use an `Operator acceptance` block with unticked boxes only when a hand check before merge is genuinely required; ordinary verification limits go under `Notes for review`.
- Many GTK stylesheet tests pin literal CSS values (`rust/crates/okp-linux-gtk/src/css.rs` around 4900–5140, `src/tests.rs`). A restyle must update those pins deliberately, keeping them as geometry/colour assertions, not delete them. `.github/source-grep-test-allowlist.txt` may only shrink.
- The repository is public: no AI attribution in commits or PR text.

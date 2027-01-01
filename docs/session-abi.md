# Session ABI (`okp_session_*`)

The native shells drive playback through one session object from the
`okp-session` crate. `okp-ffi` exports it as a small C ABI that carries JSON
documents. It is built only with the opt-in `live-mpv` feature; the default
`okp-ffi` build stays engine-independent.

The session decides and the shell renders: every command is validated by the
core player state machine before anything reaches libmpv, and the shell's view
of the player comes only from what the session reports.

## Functions

```c
OkpSession *okp_session_new(const char *config_json, char *error_buffer, uintptr_t error_capacity);
void        okp_session_free(OkpSession *session);
char       *okp_session_dispatch(const OkpSession *session, const char *command_json);
char       *okp_session_query(const OkpSession *session, const char *query_json);
void        okp_session_set_wakeup(const OkpSession *session, OkpSessionWakeup callback, void *ctx);
char       *okp_session_drain_events(const OkpSession *session);
void        okp_string_free(char *text);

bool        okp_session_render_create(const OkpSession *session, OkpSessionRenderUpdate update, void *update_ctx,
                                      char *error_buffer, uintptr_t error_capacity);
bool        okp_session_render_update(const OkpSession *session);
bool        okp_session_render(const OkpSession *session, int32_t width, int32_t height);
uint64_t    okp_session_render_report_swap(const OkpSession *session);
void        okp_session_render_destroy(const OkpSession *session);
bool        okp_session_set_subtitle_clearance(const OkpSession *session, double surface_height,
                                               double obscured_bottom);
bool        okp_session_set_secondary_subtitle_clearance(const OkpSession *session, double reference_height,
                                                         double obscured_top);
bool        okp_session_copy_preview_frame(const OkpSession *session, const char *key,
                                           uint8_t *output, uintptr_t output_len);
```

The render calls draw video frames into the framebuffer bound in the shell's
OpenGL context; see Rendering and Threading below.

When shell controls overlap the bottom of the video, the shell reports the
surface height and the bottom portion to clear in the same units. This queues a
subtitle position update without blocking the shell. Passing zero clearance
restores the configured position when the controls hide.

The macOS shell also reports the top title band while dual subtitles are shown.
The secondary clearance call takes the reference height used to scale
`sub-margin-y` and the top portion to clear, both in the same units. Passing
zero clearance restores the configured margin.

## Rendering

The render context is created with libmpv's advanced control, and the shell's
`update` callback is installed before `okp_session_render_create` returns
(a null callback is refused). One frame goes:

1. `update(update_ctx)` fires on an engine thread. It only wakes the shell's
   render thread.
2. The render thread calls `okp_session_render_update`. That also serves the
   work libmpv queues for the render thread, so it is called after every
   callback, even when nothing will be drawn. It returns true when a new frame
   is due; otherwise nothing is drawn.
3. When the shell is ready to present (macOS paces this with the display
   link), `okp_session_render` draws the frame into the bound framebuffer.
4. After the shell's flush, `okp_session_render_report_swap` tells libmpv the
   frame was presented, so it can time the next one. It returns the number of
   swaps reported to the render context so far (0 without one), so the shell
   can check that every frame it presented reached libmpv. Once libmpv has
   seen one swap it waits for a swap after every frame it presents, so a shell
   that stops reporting them drops to a few frames per second.

A shell may also redraw the current frame without a callback, after a resize
for instance: `okp_session_render`, flush, `okp_session_render_report_swap`.
While paused or idle libmpv announces no frames, so a shell that draws only
due frames draws nothing.

## Documents

All text is UTF-8 and nul-terminated. Every document is an envelope carrying
`schema_version` (currently `1`). A document with another version is refused
with `unsupported_schema_version`; one without a version, with invalid JSON, an
unknown command or an unknown field is refused with `malformed`.

Enums are externally tagged with `snake_case` names, and every variant is an
object, empty or not:

```json
{"schema_version":1,"command":{"close":{}}}
{"schema_version":1,"command":{"seek":{"seconds":-5.0,"mode":"relative","precision":"keyframe"}}}
```

This is the shape Swift's synthesised `Codable` uses for enums with labelled
associated values (decode with `.convertFromSnakeCase`). Optional values are
written as `null` and may be left out on input.

| Document | Shape |
|---|---|
| Config (`okp_session_new`) | `schema_version`, `app` (`name`, `platform`), absolute `data_dir`, `config_dir`, `cache_dir`, optional `hwdec`, ordered `mpv_options` (`name`, `value`) applied after the session defaults, optional `shell_commands` (see Command registry) |
| Command (`okp_session_dispatch`) | `{"schema_version":1,"command":{...}}`: `open`, `close`, `set_paused`, `toggle_pause`, `seek`, `set_volume`, `set_mute`, `set_speed`, `select_track` (`id: null` turns the kind off), `set_subtitle_delay`, `invoke_command {id}`, `playlist` (see Playlist), `chapters` (chapter selection/stepping and persistent bookmarks), `seek_details` (frame step, Go to Time, Copy current time, A–B loop, and preview hover cleanup), `screenshot` (`save_clean`, `save_with_subtitles`, `copy_frame`, `consume_clipboard`, `set_settings`), `clip_export` (`configure`, `start`, `start_with_audio`, `start_for_source`, `render`, `cancel`, `dismiss`), `save_video` (`prepare`, `confirm_destination`, `dismiss_picker`, `cancel`), `nudge_volume` and `toggle_mute` (see Transport controls), `add_subtitle`, `set_subtitle_scale` and `nudge_subtitle_scale` (see Tracks and subtitles), `handle_link {uri, origin}`, `handle_launch_args {args, origin}`, `set_uri_scheme_handling {enabled}` (see Native handoffs and Integration), `replay_cache {action}` (`set_enabled`, `set_limit`, `cancel_download`, `clear`), `youtube_access {action}` (`configure`, `account`, `account_cookies`, `po_token`, `po_token_unavailable`, `cookies`; see Opening files) |
| Reply | `{"schema_version":1,"result":{...}}`: `accepted {request_id}`, `no_op {}`, `rejected {reason, message}`, `failed {request_id, message}` when the engine refused an accepted command at once, `perform {}` (`invoke_command` only), `chapters {result}` for bookmark mutations (`done`, `unchanged`, `suppressed`, `failed`), `seek_details {result}` (`stepped`, `jumped`, `invalid_timecode`, `copied_time`, `ab_loop_updated`, `cleared`, `unavailable`), `screenshot {result}` (`started`, `done`, `unavailable`), `clip_export {result}` (`configured`, `started`, `preview_started`, `cancelling`, `dismissed`, `rejected`), `save_video {result}` (`prepared`, `started`, `choose_again`, `done`, `unavailable`), or `applied {}` when the session carried the command out itself and nothing reached libmpv yet |
| Query (`okp_session_query`) | `{"schema_version":1,"query":{...}}`: `snapshot {}`, answered with `result.snapshot.snapshot` (the full state); `command_registry {fullscreen, mini_player}` (both optional), answered with `result.command_registry.commands`; `shortcut_table {}`, answered with `result.shortcut_table.shortcuts`; `repeating_shortcuts {}`, answered with `result.repeating_shortcuts.actions`; `playlist {}`, answered with `result.playlist.playlist`; `queue_view {}`, answered with `result.queue_view.view` (see Playlist); `chapters {}`, answered with `result.chapters.view` (chapters, current index, prev/next eligibility, and bookmarks); `chapter_frames {}`, answered with `result.chapter_frames` (see [Chapter previews](#chapter-previews)); `captions {}`, answered with `result.captions.captions` (see [Subtitles of YouTube](#subtitles-of-youtube)); `seek_details {}`, answered with `result.seek_details.view` (FPS/frame readout, Go to Time defaults, live fallback, preview capability, and A–B loop); `seek_preview {fraction}`, answered with `result.seek_preview.preview` (hover time/chapter and scheduled thumbnail status); `screenshot_settings {}`, answered with `result.screenshot_settings.settings` (format choices, configured and effective save folder); `clip_export {start_text, end_text, format}` (all optional), answered with `result.clip_export.view` (source/range eligibility, suggested filename, and active/recent export job); `save_video {}`, answered with `result.save_video.state` (active save phase, progress, and remembered saved path for the active online URL); `transport {at}` (`at` optional), answered with `result.transport.transport` (see Transport controls); `tracks {}`, answered with `result.tracks.tracks` (see Tracks and subtitles); `status_surface {}`, answered with `result.status_surface.surface` (see Status surface and notices); `window_fit`, `initial_window_fit` and `video_click` (see Window queries); `open_formats {}`, `open_paths {paths}`, `open_url_state {}`, `plan_open_url {text}` (see Opening files); `inspect_link {uri}`, `integration_status {probe}`, and `replay_cache {}` (see Native handoffs and Integration); or `result.rejected`; `history` queries are below |
| Event batch (`okp_session_drain_events`) | `{"schema_version":1,"events":[...]}` |

An open source is `{"kind":"local"|"url","location":"..."}`. Direct stream URLs
are handed straight to libmpv. Page URLs that need an extractor (YouTube and
X/Twitter) are resolved off-thread through a user-installed `yt-dlp` binary,
keeping the canonical submitted URL as the session's source, playlist, history,
status, and retry identity while handing the resolved stream URL(s) and
file-local options (`force-media-title`, `audio-file`, `user-agent`, `referrer`,
`start`) to libmpv. `resume_from` is where playback of that media starts.
`audio_track` and `subtitle_track` are selected once the file has loaded, and
only if it has a track of that kind and id; otherwise libmpv's own choice
stands. Track choices and the subtitle delay belong to one file: the next open
starts from libmpv's defaults again, whatever was selected or set while the
previous file played. One thing goes on: what `select_track` and
`select_secondary` chose, `null` included, is given to the later entries of the
same queue that have the same tracks and no History entry, and is theirs from
then on. Subtitles that were turned off stay off with other tracks too, until the
viewer adds a file of them (`add_subtitle`). A queue
that begins with a file History knows goes on with the choices of its entry.
Tracks are the same when number, language, title and origin agree. The choices
of a private session stay in its queue.

A file that neither its History entry nor the queue says anything about gets its
first subtitles by the language of the last `select_track` for a subtitle, in
whatever file that was, or none after `null`. The settings keep it as
`subtitles.last_choice`, so it holds after a restart; a change of the default
language ends it. After it the default languages count. Of one language the
full text goes first, then the one for the hard of hearing, and a forced one only
when there is nothing else. A file with none of these languages shows no
subtitles from the inside, not even those it marks as default or forced; a
subtitle file beside it comes on as before.
What a file got this way is no choice of its own, `scene_selection` does not call it
carried, and the next choice counts for it too. `add_subtitle` ends a `null`. A
private session uses the last choice and does not change it. None of this counts
for a film whose subtitles, or Off, were chosen on its page in the library.

A position before the start of the media (a negative `resume_from` or absolute
`seek`) means the start.

The snapshot carries `status`, `source`, `time_pos`, `duration`, `volume`,
`mute`, `speed`, `subtitle_delay`, `tracks`, `chapters`, `end_reason`, `title`,
`video` (`width`, `height`, `display_aspect`), `buffering`, `cache_ahead`,
`seeking`, `presented` and `picture_kept`. While `seeking` is true, `time_pos` is where the
player is going and not yet a place: a server can still refuse it, so a shell
does not keep it. `presented` is true once the engine has shown the first frame
of this source or begun its sound. Before that, a surface can still hold the
picture of the source before, so a shell does not show it. It stays true through
a seek and a pause. `picture_kept` says that the picture from before is of this
same source, opened again right behind itself, as Repeat does. A shell that
shows it may go on until `presented`. Another source in between, `close` and a
switch of the private session end it.

The golden documents in `rust/crates/okp-session/fixtures/` (the playlist's
are the `playlist-*.json` ones) pin every shape and every enum value. Change
them only together with the protocol. The watch history's are in its
`history/` subdirectory; a shell test that checks it covers every fixture in
the directory and below notices a new document.

### Video settings and geometry

- `video_settings {edit}` applies and saves one edit. Use `set_hardware_decode {enabled}` for automatic platform decode or software, and `set_picture_adjustment {adjustment, value}` for brightness, contrast, saturation or gamma. An explicit engine decoder override makes the toggle read-only. Picture values are clamped to the shared adjustment limits.
- `video_settings {}` returns `result.video_settings.settings`, including requested and effective decoder, source dynamic range, engine-managed HDR handling and picture adjustment values. A missing decoder or source transfer means the engine has yet to report it. Refresh on `video_settings_changed {}`.
- Invoke the shared Video registry commands for aspect, zoom, pan, fill, rotation, deinterlace and reset. A transform applies to active video and is remembered per source outside Private Session. The snapshot's video size is the display size used for window fitting. Zoom, pan and fill affect the picture within that window.

## Compatibility within a version

Within one `schema_version` the protocol only grows. A new command, query or
event, or a reply variant that answers only a new command, keeps the version.
A shell built before the addition keeps working because it follows two rules:

- It skips an event it does not know. Each event is its own entry of
  `events`, so the shell decodes the entries one by one and drops an entry
  whose name it does not know; it never discards the rest of the batch. Swift's
  synthesised `Codable` fails a whole `[Event]` on an unknown case, so decode
  each entry on its own. For example, a session that has the playlist sends
  `playlist_changed` after an `open`, whether or not the shell uses the
  playlist.
- It gets new reply and query-result variants only for the commands and queries
  it sends: `applied` answers only playlist commands, and `result.playlist`
  answers only the playlist query.

Everything else bumps `schema_version`: a new, renamed or removed field or enum
value in an existing document, a new snapshot field, or a changed meaning. A
session refuses documents of another version, so a shell and a session with
different versions do not talk at all.

## Window queries

Window queries use okp-core's rules, so every shell
sizes its window and reads clicks on the video the same way.

- `window_fit {video, backing_scale, visible_frame, min_size, chrome}` gives the
  frame of a window fitted to a video: `result.window_fit.frame`
  (`{x, y, width, height}`), or `null` when there is nothing to fit. `video` is
  the snapshot's video size in pixels, `backing_scale` the screen's device
  pixels per logical unit, `visible_frame` the part of the screen windows may
  use, the optional `min_size` the window's minimum, and the optional `chrome`
  the room the window's own controls take outside the video area (`{width,
  height}`: a bar below the video, a panel beside it). The video is shown at no
  more than one video pixel per device pixel, inside core's desktop margin and
  title-strip reserve, fitted to the screen less `chrome`; the frame is that
  size plus `chrome`, centered in `visible_frame`, so the video area itself has
  the video's aspect. A fit below `min_size` grows to it with the video area's
  aspect. `x`, `y` is the corner with the smallest coordinates, so the same
  numbers work for y-down desktops and for AppKit's bottom-left screen
  coordinates. The frame is the window's content; the shell's title strip lies
  over the video. It reads no session state.
- `initial_window_fit {backing_scale, visible_frame, min_size, chrome}` gives
  the fit the current source is owed, as `result.window_fit.frame`: once per
  opened source, the `window_fit` frame for the first video size the snapshot
  reports while that source is loaded. Answering takes the fit; every other
  answer is `null`: before the size is known, after the fit was taken, for a
  source without video, and for a fit still owed to a source that a later open
  or a close replaced (core `InitialFitState`, keyed by a source generation the
  session starts on every accepted `open` and `close`). A shell can ask after
  every batch with a video size; only the first answer for a source resizes
  the window. A shell in fullscreen asks too and drops the frame, so a later
  exit from fullscreen is not refitted.
- `compact_window_size {video, maximum, proposed, current}` returns
  `result.compact_window_size.size`. With both resize measurements omitted it
  sizes the shorter edge to 270 points. During resize the axis with the larger
  change leads. The shorter edge stops at 160 points unless keeping the video
  on the display requires a smaller window.
- `compact_window_placement {frame, visible_frame, snap}` returns
  `result.window_fit.frame`, preserving the saved rectangle where it fits.
  With `snap` enabled it first settles a frame released near a corner at the
  16-point inset. Both compact geometry queries read no session state.
- `video_click {press_count}` says what a primary-button release with that
  click count on the video means: `result.video_click.intent` is
  `schedule_play_pause` (toggle pause once the double-click interval passes
  without a second click), `cancel_play_pause_and_toggle_fullscreen` (drop that
  pending toggle and toggle fullscreen) or `ignore`. The shell owns the timer.
  It reads no session state.
- `okp_session_video_click(session, count)` commits a primary-button release
  immediately and returns whether the shell should toggle fullscreen. macOS
  uses this entry point for both normal and compact video surfaces. A second
  release restores the prior pause state only for the same source generation.
  Pass zero to discard the gesture after a drag or a view change.

## Command registry

The registry is everything a menu or a key can run: the core player command
registry (the commands of the Linux command menu, with their ids and labels)
followed by the bindable keyboard actions no registry command covers
(`seek-back`, `volume-up`, `mute`, `next-item`, the subtitle nudges, ...),
under their shortcut action ids. Each `command_registry` row carries `id`,
`group`, `menu` (the place in the Linux command menu, `null` for a
keyboard-only command), `label`, `available`, `enabled`, `checked` and
`shortcut`, the primary chord bound to it on the config's platform.
`enabled`, `checked` and the state-dependent labels ("Mute" checked while
muted, that is while libmpv's mute flag is on or the level is 0, as the
transport view's `muted`; "Exit fullscreen") are resolved against the session state at the time
of the query, the session playlist included: `next-item` and `previous-item`
are enabled while it holds two items or more. The window state is the shell's, so it passes `fullscreen` and
`mini_player` in the query. Query when a menu opens; no event announces a
change.

`command_surface {fullscreen, page, query}` answers with
`result.command_surface.surface`, including `preferred_width` and
`max_height` in points. `compact_command_surface {page, query}` returns the
same document with the compact window's command state and width. An empty
query returns the curated `page`. A
nonempty query searches labels, keywords and platform shortcuts across all
pages. Entries are `command {row}`, `page {page, label}`, `group {label}`
for search groups, or `separator {}`.
The root uses `page: "top_level"`. Rows carry the same availability and state
as the registry, so the context surface can show disabled commands.

The session runs some commands itself: `play-pause`, `close-media`,
`seek-back`/`seek-forward` (5 s), `volume-down`/`volume-up` (a
`nudge_volume` of 5 points), `mute` (a `toggle_mute`),
`subtitle-delay-back`/`subtitle-delay-forward` (0.05 s, from the delay asked
for last), `subtitle-size-down`/`subtitle-size-up` (0.1, as
`nudge_subtitle_scale`). The volume steps and mute go through the same volume
model as the transport controls (see Transport controls): a step builds on the
level asked for last, and `mute` unmutes a mute made from the controls and the
other way round. For these, `enabled` is exactly when the session accepts the
command:
`play-pause`, the seeks and the subtitle nudges while the status is `playing`
or `paused` (not while a file opens, after it ends or after a load error,
although the source stays set), `close-media` while the status is not `idle`,
and volume and mute always. The rest are carried out by the shell (dialogs,
window, clipboard). A shell lists the ones it implements in the config's
`shell_commands`; a command that neither the session nor the shell carries
out is `available: false`, and the shell should hide it. An id in
`shell_commands` that is not in the registry fails `okp_session_new`.

On macOS the session also handles `speed-up` (Shift+Period) and `speed-down`
(Shift+Comma) during playback and while paused. Each invocation selects the
nearest strictly higher or lower preset from the transport menu and dispatches
`set_speed`. Rapid presses build on the last successful request until the
engine reports it. The session returns `no_op` if there is no preset in that
direction and rejects the command with `no_active_media` outside playback.

`invoke_command {id}` answers `rejected` with `unknown_command` for an id
outside the registry and `unavailable` for an unavailable command. A command
the session runs is dispatched as the session command it stands for and
answered like one (`accepted`, `no_op`, `rejected`, `failed`). A command the
shell carries out is answered `perform {}`: the shell runs it, gating it on
the `enabled` state it queried.

`shortcut_table` rows carry `action`, its display `label`, `command` (the registry
id to invoke), `primary` and `secondary`. A slot can be null, for example when
an older profile's explicit assignment shadows a newer platform default. A chord is
`{"key", "modifiers": {"ctrl", "alt", "shift", "cmd"}, "label"}`: `key` is
the canonical key name (`space`, `comma`, `Left`, `o`) and `label` the display
text (`Shift+Cmd+O`). On macOS, the table and the command registry reflect the
saved assignments. The menu bar displays the first Cmd chord for a command.

`edit_shortcuts {edit}` accepts `assign {action, slot, chord}`,
`clear_secondary {action}`, `reset {action}`, or `reset_all {}` on macOS. The
slots are `primary` and `secondary`. The session rejects duplicates and
reserved combinations, including File → History's Cmd+Y, with
`invalid_argument`. A row reset can also report a
conflict if another action now uses a default for that row. A successful edit
persists the bindings and immediately updates the table and command registry.

`repeating_shortcuts` lists the actions whose key repeats while held (seek,
frame, volume, subtitle delay, size and cue steps, plus speed on macOS).
Each auto-repeat runs the action again. Every other action runs once per physical press (core
`key_press`), so a held Space, M or F toggles once. The list is pinned by
`query-reply-repeating-shortcuts.json`.

## Transport controls

The `osc_layout {width, spacing, padding, slots}` query arranges measured slots
using the core's adaptive OSC policy. Each input slot carries its canonical
`id`, its `min_width`, and an optional `required` flag. Measures use the shell's
whole logical units. The result at `result.osc_layout.layout` lists placements
in input order with visibility, content-relative x, allocated width, and the
effective spacing and padding. An omitted button remains available through the
shell's More menu.

The `transport` query answers what the transport controls show for the
current snapshot, computed with the core's rules so a shell does not repeat
them. A shell asks for it after each drained batch.

| Field | Meaning (core rule) |
|---|---|
| `elapsed` | `MM:SS`, or `HH:MM:SS` from the first hour (`time_code::format_clock`) |
| `remaining`, `total` | the trailing label in either mode; `--:--` for a URL without a known duration, `-00:00` / `00:00` for a local file still loading (`time_code::format_trailing`) |
| `progress` | the playhead as a fraction of the duration, 0 while it is unknown |
| `buffered` | how far the cache reaches, as a fraction (`timeline_buffer::fraction`) |
| `chapter_ticks` | chapter starts as fractions (`chapter_math::fractions`) |
| `seekable` | media is loaded and its duration known |
| `volume` | `level`, `max` (130), `fraction`, `unity_fraction` (100 %), `muted` (muted or 0 %), `boosted`, `readout` (`Muted`, `85%`, `54.7%`) (`volume`) |
| `speed`, `speeds` | the current speed as `1.00×` and the menu choices 0.5, 0.75, 1, 1.25, 1.5 and 2× with `selected` |
| `osc` | `revealed` and `hidden`: the controls' `visible`, `mapped`, `focusable` and `hit_testable` while shown and once hidden for inactivity (`osc_visibility::project`); `auto_hide`: they hide after `hide_after_ms` (2500, PRD P1-D6) without activity, only while media plays |

With `"at": <seconds>` the time readout and `progress` are projected at that
position instead of the playhead, which is what a scrubber shows while it is
dragged; `buffered` stays with the playhead.

`{"nudge_volume":{"delta":<percent>}}` changes the volume relative to the
level the session asked libmpv for last, or the reported level when libmpv has
caught up, clamped to 0-130 % (`volume::VolumeState::nudge`). It is forwarded
as a `set_volume` and answered like one. libmpv reports volume changes
asynchronously, so nudges that arrive faster than its reports (a scroll wheel)
all count instead of each building on the same stale report
(`volume::reconcile_observed_level`).

`{"toggle_mute":{}}` mutes the way the core and the Linux player do: mute is a
level of 0 that remembers the last level above it, and the next toggle goes
back there (`volume::VolumeState::toggle_mute`). The remembered level is the
last level above 0 that was asked for or reported, so a slider dragged to 0 %
or a level nudged down to 0 is unmuted by the same toggle, and a nudge or a
`set_volume` above 0 is audible again. It is forwarded as a `set_volume` and
built on the level asked for last, like a nudge. `set_mute` is libmpv's
separate mute flag, which leaves the level alone; while it is on, `toggle_mute`
is forwarded as `set_mute(false)` instead, so the first toggle always clears it.

The documents are pinned by `rust/crates/okp-session/fixtures/transport/`.

## Settings and Appearance

`settings {}` returns the saved theme, the ordered rail destinations and the
separate About destination in `result.settings.settings`. Each destination
has an ID, title and availability. `settings_search {text}` returns matching
labels and their destinations in `result.settings_search.hits`.

`set_appearance_theme {theme}` accepts `light`, `dark` or `auto`. The session saves
the edit to `config_dir/settings.json` before replying `applied`. It replies
`no_op` for the current value and `rejected` if it cannot read or save the
profile. Rejection leaves the previous theme active. The shell applies the
confirmed theme and resolves Auto against the system's effective appearance.

Rust and Swift share fixtures in `rust/crates/okp-session/fixtures/settings/`.

### Audio settings

`audio_settings {}` projects output devices, the saved device preference, the
selected mpv route, available processing flags, observed output channels and
volume, and the active audio tracks. `auto` delegates routing to the system.
A disconnected preferred route falls back to Auto and is tried again when it
returns. Unsupported or unreported properties are null.
The normalization readback includes whether the runtime uses ReplayGain tags
when dynamic normalization is unavailable.

`audio_settings {action}` supports `set_device`, `set_normalization`,
`set_downmix`, `set_language`, and `set_delay`. A failed live or profile edit
keeps the previous choice. The language applies to opens without an explicit
track choice. Delay is expressed in seconds and remembered for the file in
watch history. The shell uses `set_volume` for the current level and
`set_playback_settings` for the starting volume. An `audio_settings_changed`
event asks the shell to refresh the projection.

## Media Information

The `media_information {}` query returns `source_generation`, playback `status`
and an optional `information` in `result.media_information`. The information
contains Summary sections, Stream sections and tracks, Statistics sections,
a display title and `clipboard_text`. Rows carry values reported by libmpv.
An unavailable diagnostic is omitted. The information is null while the
active load is unready or its diagnostic sample is unavailable.

The `media_information_with_page {app_build, platform}` query returns the same
sample in `result.media_information_with_page` and opts into an optional
`information.youtube` object. Its `page_url` is the canonical HTTPS watch page
for the original video. Its optional `description` is plain text from the
existing playback resolver and may arrive after playback starts. Recheck
both the generation and the page before opening it in the default browser.
Never use engine addresses, free-form text or a path as a browser target.

A Facebook or Instagram video has `information.web_page` instead: the same
fields plus `site` (`Facebook` or `Instagram`), with `page_url` the page the
viewer opened without its tracking parameters. Both objects may carry
`channel_url`, the `https` address of the channel's or author's own page.

`information.description_parts` is the description cut into runs, in order;
their `text` joined together is the description. A run with `seconds` is a time
code: a click seeks this source there. A run with `url` is a web link: a click
opens it in the default browser. A run has at most one of the two, and one with
neither is plain text. A shell draws the runs, reads no markup in them and looks
for no links or times of its own. The rule for what counts as a time code or a
link is in `okp_core::description_text`. A time at or past the end stays text,
and a live stream has no time codes. The field is absent without a description.

The engine samples the current entry on its observation thread. A visible
utility can repeat the query to request another statistics sample. When the
source generation changes, the utility can reset its scroll position and
wait for the replacement's information. Use `clipboard_text` for Copy All.
It contains the shareable diagnostics and omits source locators, titles
and free-form tags.

## Tracks and subtitles

The `tracks` query answers what the audio and subtitle menus show, with the
core's rules, so a shell neither labels a track nor formats a readout. A shell
asks for it when a menu opens, after each drained batch while one is shown,
and after it changed the delay or the size.

| Field | Meaning (core rule) |
|---|---|
| `audio` | audio tracks in libmpv order followed by unopened Jellyfin translations, each `{id, label, selected}` with optional `audio_detail` |
| `subtitles` | `Off` (`id: null`, selected while no primary subtitle is active) first, then the subtitle tracks with the primary selection |
| `label` | the one-line descriptor: name (title, else language, else `Track N`), language, channels and codec for audio; format, `Image`, `Native style` and `External` or `Default` for subtitles (`track_label`) |
| `audio_detail` | optional suffix of an audio row’s `label`, covering the language, channels and codec displayed on a separate line in the switcher |
| `subtitle_delay` | `{value, label, reported}`: seconds and `+250 ms` / `0 ms` (`subtitle_delay::format_label`) |
| `subtitle_scale` | `{value, label, reported}`: the size factor and `110%` |
| `adjustable` | media is `playing` or `paused`, so a file can be added and the delay and size changed |

A row's `id` goes to `select_track` with the menu's kind; `null` turns subtitles
off. Treat each audio ID as an opaque signed 64-bit value, valid only for the
current playback. Read the menu again after a track change.

- Local video discovers matching audio files such as `Film.ru.m4a` beside
  `Film.mp4`. The movie's audio remains the default unless an explicit player
  preference selects another track. Subtitle auto-load is independent.
- During Jellyfin Direct Play, the menu lists external AAC tracks in M4A from
  the selected edition's playback information. Selecting one opens a seekable
  stream through the [OK Player Audio plugin](../jellyfin/OKPlayer.Audio/README.md).
  The engine's real track replaces the unopened choice. Closing the video or
  signing out revokes access. The menu carries no file path or authorization
  header. The current clip export uses the first embedded audio track.

- `{"add_subtitle":{"path":"/…/film.en.srt"}}` loads a subtitle file for the
  current media and selects it (`sub-add … select`). A path whose extension is
  not a subtitle's (`.srt`, `.ass`, `.ssa`, `.sub`, `.vtt`, `.idx`, `.sup`) is
  `rejected` with `invalid_argument`; without loaded media it is `rejected`
  with `no_active_media`. libmpv reads the file after the reply: a file it
  cannot read is reported by an `error` event (`command_failed`) with the
  command's `request_id`.
- `{"set_subtitle_scale":{"scale":1.2}}` sets the subtitle size, kept within
  0.25-4 (`subtitle_style::normalized_scale`). `{"nudge_subtitle_scale":{"delta":0.1}}`
  changes it from the size asked for last, or the reported one, to the nearest
  hundredth, and is forwarded as a `set_subtitle_scale`. Both need loaded media
  and a finite value. `tracks` reports the live size. With a settings profile,
  each file starts with the profile default and restores any size saved for it.
- With external auto-load enabled, same-stem subtitles beside the media load
  as external tracks. For example,
  `movie.en.hi.srt` next to `movie.mkv` appears as
  `English (SDH) · SRT · External`. Language and flags can appear in either
  order, and libmpv gets the language before it selects a track.

libmpv reports the delay and the size asynchronously. Until it does, the
values asked for lead: delay and size keys pressed faster than its reports all
count, and `tracks` reads the new value at once in `value` and `label`.
`reported` is libmpv's own last report (`null` before its first), so a shell or
a test can tell when a change has reached libmpv. The snapshot's
`subtitle_delay` follows when libmpv reports it.

The documents are pinned by `rust/crates/okp-session/fixtures/tracks/`.

`subtitle_settings {}` returns the profile defaults and the current media's
primary and secondary track choices, delay, size and available actions. Query
it again after `subtitles_changed`. Send advanced actions through
`subtitles {action}` and read `subtitles {result}`.

- `update_settings` edits the supplied defaults only. `scale`, `position`
  and `style` apply live. `default_language` and `auto_load_external` affect
  future opens. `clear_default_language: true` leaves no language and forgets
  the last choice: until the viewer makes one, a film shows no subtitles from
  the inside. Track choices and `set_subtitle_delay` are per-file.
- `select_secondary {id}` selects an additional track. A null ID turns it
  off. The primary and secondary selections cannot share a track.
- `secondary_on_pause {enabled}` changes when libmpv shows the second track.
  When enabled, it appears during pause and dialogue replay. Both tracks
  stay selected. This session-only flag is omitted in the settings view
  when false.
- `restore {id, path, remembered}` gives the film the choice that a shell remembers for
  it, or makes by the language of Settings: a track, Off (null ID), or the
  track from the file at `path`. While the player does not have that file yet
  the answer is `no_op`: ask again when the tracks change. It works like
  `select_track`, but neither starts nor ends a pick that goes on along the queue. The exception
  is a track or Off sent with `remembered: true` for the first film of a queue,
  which goes on unless the viewer has picked a subtitle there.
- `replay_dialogue {}` replays the current or recent SRT, ASS or LRC line with
  350 ms of lead-in, accounting for the live delay. When no nearby line
  can be indexed, playback backs up by up to six seconds. With subtitles
  Off, the session temporarily selects the last primary track or an
  available alternative. Nothing about this temporary choice is written to
  history. A paused replay pauses again at the original position. Manual
  selection, seek, pause and opening another source interrupt the replay.
  An active A–B loop or an unseekable live stream prevents replay.
- `step_cue {direction}` steps backward or forward in the primary track.
  `subtitle_search {query, limit?}` searches supported external SRT, ASS and LRC
  files. A phrase split across two SRT cues at most 1.5 seconds apart
  returns the first cue's start. Supply a match's `start_seconds` and
  `context` to `seek_to_cue`.
  The session verifies the source and track and applies the live subtitle delay.
- `sync_cue {cue_index, context}` aligns a hit from the latest search to the live
  position without seeking. `undo_cue_sync {context}` restores the previous delay
  if the same file and track are active and the applied value is still current.
  Per-file memory and Private Session follow the normal subtitle delay rules.
- `drift_anchor {cue_index, context, first}` pairs an external SRT search
  hit with the live media clock. Send `first: true` at line A and
  `first: false` at a line B at least ten subtitle seconds later. The
  second call returns `retimed_srt {text}` with a plain-text SubRip copy.
  Both anchors must belong to unchanged subtitle text. Timing adjustments
  over 7% are refused. The shell offers a new file without replacing any
  existing file. The current selection and delay are unchanged.
- `scene_selection {}` is a separate metadata query. The result carries
  `source_generation`, `path` and `track_id` for the searchable primary
  external SRT, ASS or LRC track. The last two fields are null without a supported
  absolute UTF-8 path. `subtitle_carried` is true when the session gave this
  source a subtitle, or Off, picked by hand in an earlier entry of the queue.
  `subtitle_run` is a number that stays the same while the subtitle language, or
  Off, may go on from one opening to the next: along the rows of one queue, and
  never into or out of a private session.
  This query never reads subtitle contents. Check the
  generation and track again before applying an asynchronous result.
- `subtitle_now {}` asks the engine itself for the primary subtitle and the
  delay, because its reports right after a command are still from before it.
  `answer` has `source_generation`, `track_id`, `path` and `delay`. It is null
  when the engine does not answer within 100 ms, when it still owes an earlier
  answer, or when something else has opened meanwhile. Other calls do not wait
  for it.
- `cycle_style` steps through the curated text presets. ASS/SSA keeps its
  authored style and image subtitles retain their bitmap appearance.
- Legacy `attempt_scribe` and `attempt_online_search` actions still return
  `unavailable`. Their settings badges only describe those two actions.
  The macOS Get Subtitles panel uses a separate
  `okp_subtitle_services_new/request/free` handle off the main queue.
  It supports local movies and Jellyfin Direct Play. Private Session allows
  local imports only.

The advanced documents are pinned by `rust/crates/okp-session/fixtures/subtitles/`.

### Subtitle services and local scene search

Use a single worker queue per subtitle service handle and a fresh handle for
each movie. Include the current `private` flag, an `action` and exactly one
source field in every request. Never log requests or replies. Release each
returned string with `okp_string_free`.

- For a local movie, pass the absolute `media` path. `suggest` returns a local
  title. `local` reads an SRT or timed JSON file. `fetch` reads a Scribe
  transcript by reference. After either preview, `save` creates a new sidecar
  for the same movie. For generation, use `prepare` with the interval, review
  the destination, costs and archive with the user, then `upload` the extracted
  audio to that origin. `job` checks a submitted job by ID.
- For Jellyfin Direct Play, pass `"jellyfin": true` and omit `media`. Keep the
  stream locator in the shell. `local` previews an absolute UTF-8 SRT `path`.
  `save` (Load in the panel) checks that the bytes still match the preview,
  consumes it on success and returns the original `path` without writing a
  file. Check that the same stream is active before attaching the track.
  To use an SRT already on Jellyfin outside Private Session, use the
  [Direct Play interface](#jellyfin-catalogue-and-direct-play) separately.

For either source outside Private Session, `search` prepares a browser URL
from the user-reviewed `title` and `language` only. Open it only on an explicit
request and recheck playback and privacy after awaiting the reply.

Call `okp_scene_context(path, position, delay, since, query)` on a worker
with the current external subtitle file. Times are seconds. A null query
requests recap candidates from completed cues within the supplied interval.
For search pass a nonempty UTF-8 query. The shell tracks uninterrupted viewing,
validates the selection on return and can rank the supplied evidence on device.

`okp_picture_times(through, recent)` returns up to 120 sample times through
the playhead. The recent interval covers at most 120 seconds. The native
decoder checks actual frame times and supplies observations to
`okp_picture_results` as JSON with `through`, `query`, `similar` and `frames`.
Each observation has `time`, `text`, `labels` and optional feature `distance`.
Results are zero-based indices into those observations. The shell retains
the images only while the sheet is open. Release the owned JSON results
of all three functions with `okp_string_free`.

## Audio presentation

The `audio_metadata` query returns the current published source and a `value`
containing optional `title`, `artist`, and `album` tags. The value exists for
loaded media with audio and no video tracks other than attached pictures,
including untagged audio. It is null while opening and for video. The source
lets the shell match this answer to the file shown by its last drained batch.

The `lyrics {at}` query (`at` optional) returns `result.lyrics.lyrics` for local
sidecar `.lrc` lyrics discovered and parsed by `okp-core` off the caller and
event threads: `source`, monotonic `generation`, canonical `header` (`LYRICS` or
`LYRICS · NOT SYNCED`), `state` (`unavailable`, `loading`, `synced`, `plain`,
`missing`, `invalid`), optional fallback `message`, renderable `lines`
(`{time_seconds, text, is_gap}`), and `active_index` at `at` or the published
`time_pos` (synced only). An accepted `open` or `close` advances `generation`,
cancels any in-flight sidecar read, and clears previous track lyrics immediately
so stale results never follow a track switch. A discrete `lyrics_changed {}`
event announces when the session's lyrics state updates.

On-demand Level 1 LRCLIB lookup and local disk caching are exposed through the
additive `lyrics_lookup {at}` query (`result.lyrics_lookup.lyrics`) and the
`lyrics {action}` command (`lookup {}`, `cancel {}`, and
`configure {base_url, timeout_ms}`). Opening an audio track only reads a local
sidecar `.lrc` and the metadata-keyed disk cache under `cache_dir/lyrics` — no
outbound network request leaves until the shell explicitly dispatches
`lyrics {action: {lookup: {}}}`. Sidecar `.lrc` always wins over cache and
LRCLIB; cache wins over LRCLIB; Private Session suppresses both outbound
requests and cache writes and cancels any in-flight online lookup immediately.
`lyrics_lookup` reports `state` (`unavailable`, `loading`, `synced`, `plain`,
`instrumental`, `missing`, `invalid`, `not_found`, `error`), `origin` (`none`,
`sidecar`, `cache`, `lrclib_exact`, `lrclib_search`), `message`, `detail`,
`lines`, `active_index`, `lookup_in_flight`, `can_lookup_online`, and
`private_session`.

The separate `lyrics_stage {at}` query opts into word timing. Its
`result.lyrics_stage.lyrics` carries the lookup fields plus an optional `stage`
array of up to 16 cues over the next 250 ms of media time. Only Stage can
advance the line to an earlier first word (up to two seconds before the line
stamp, keeping the preceding line reachable). The first cue is the state at the
query position. Each subsequent cue replaces it at `at_seconds`. The zero-based
`line_index` is null before the first line. A non-null `word` gives `location`
and `length` in UTF-16 code units of that line's normalized `text`, in logical
order. A null word clears the word highlight, including at a final sung-end tag.
If `stage` is absent, render `active_index` alone. Schedule transitions at playback
speed while playing and discard pending cues on pause, buffering, seek, track
change or a newer reply. The existing `lyrics` and `lyrics_lookup` replies
retain line timestamps and never include `stage`, even for Enhanced LRC.

Stage rehearsal adds three `lyrics {action}` commands. Each takes the sheet's
`generation` to keep a menu left open across a track change from affecting the
new song. These choices live in memory for this track.

- `practice {generation, role, hints}` selects `solo`, `duet`, `a` or `b` and
  `words`, `initials`, `rhythm` or `fade`. Duet alternates sung lines, skipping
  gaps. A or B keeps the partner's words visible. Fade gives all words on
  pass one, first letters on pass two and dots on subsequent passes.
- `loop_phrase {generation, first_line, line_count, guide}` loops up to 1, 2
  or 4 lines beginning at the zero-based sung line via the engine's A–B loop.
  It keeps the current pause state and refuses to overwrite a manual loop.
  Optional guidance requires both stems in instrumental mode. It requests 50%,
  25% then 0% vocals, without writing the saved vocal preference. A manual
  vocal-level or mode selection takes over immediately.
- `end_phrase {generation}` releases a Stage loop and its guide. The shell
  sends it when leaving Stage. Clearing A–B also ends rehearsal.

Only `lyrics_stage` can include the optional `practice` object. Its `parts`
array is empty for solo, otherwise one `a`, `b` or null per line. The optional
`pass` and `guide_percent` follow the engine clock. Render the projected text
as supplied. Hint masks preserve UTF-16 ranges and leave source files alone.

The documents are pinned by `rust/crates/okp-session/fixtures/lyrics/`.

## Events

A batch holds at most one `snapshot_changed` event, first, and then at most one
`playlist_changed` event carrying the whole playlist as it is at the drain. The
`snapshot_changed` event's `changes` list
the latest value of every snapshot field that changed since the previous batch,
in snapshot order, each as `{"<field>":{"value":...}}`. A field that changed
several times between drains appears once. Applying the changes in order to the
snapshot from a query gives the session's state as of the drain.

`film_repeated {}` says that a film of a server played to its end and begins
again in the same open stream: the source stays and `status` never says `ended`.
A shell that keeps the place in the film marks it as watched and follows it on.
`film_ended {source, duration?}` says that `source` played to its honest end,
before any event of what follows. The queue can open the next item at once:
`status` then never says `ended`, and the snapshot already shows that item. An
item that failed, broke off, was left with Next, or repeats in its open stream
has no such event.
`film_cut_short {place}` says that the connection to the server broke, with the
place that was last played: `time_pos` can have been the target of a seek that
never arrived.

`error` events (`kind`, `message`, `request_id` when the error answers a
command), `history` events and `notice` events (see Status surface and
notices) follow in the order they happened, and `shutdown` comes last. The
kinds are `load_failed`, `command_failed`, `engine`, and `nothing_playable`
(see Playlist).

`time_pos` and `cache_ahead` change on every frame. On their own they are
published at most about ten times a second; whenever another field changes they
are published with it at once.

## Status surface and notices

The `status_surface` query answers what covers the video now, so every shell
shows the same loading, buffering and failure states. A shell asks for it
after each drained batch, and after it dispatches an `open`.
`result.status_surface.surface` is one of:

| Surface | When |
|---|---|
| `failed {card}` | the current source did not play: the open was refused, or its load ended with an engine error or a decoder failure; it stays until the next accepted `open` or `close` |
| `url_opening {view}` | a URL is resolving or libmpv is opening the stream |
| `loading {label}` | a file is opening (`Opening film.mkv`) |
| `buffering {percent, label}` | playback waits for libmpv's cache or for at least 300 ms of a remote seek or idle decoder while playing. During a cache pause, `percent` is libmpv's `cache-buffering-state` (0-100) if available. Otherwise it is `null`. The label reads `Buffering 45%` or `Buffering…`. A user pause clears this indicator |
| `clear {}` | none of these |

While a URL opens, each phase emits `url_open_progress {progress}`. The
`progress` object carries the open's `request_id`, `started_at_unix_ms`,
`step` and the optional `attempt` and `max_attempts`. The maximum includes
recovery steps whose verification material may be unavailable. The
`url_opening.view` also supplies `label`, `elapsed_seconds` for the current
phase, `highlight`, `cancel_label`, and optional `title` and `thumbnail_url`.
The shell queries the view on progress and `url_open_preview_changed {}`,
and may refresh it once a second for the elapsed time. The
`cancel_url_open {request_id}` command returns the matching in-flight open
to idle. A stale request id is a no-op.

The surfaces are checked in table order. The `card` is the core's classification of
the failure (`playback_failure::diagnose_mpv_failure` and `diagnose_mpv_eof`,
or `PlaybackFailureDiagnostic::application` for an open the engine refused):
`kind` (`missing_codec`, `renderer`, `application`, `sign_in_required`), `title`, `message`,
`detail` (the copyable `network_media::failure_detail`: source and short
reason, never the engine log), `source` (what Retry opens again, with a plain
`open`) and `actions`, the buttons left to right as `{action, label}`:
`retry` "Retry", `open_another` "Open another", `copy_details` "Copy details".
A `sign_in_required` card (YouTube's bot wall, when only the player's own
YouTube sign-in is left to try) has `sign_in_to_youtube` "Sign in to YouTube",
`retry` and `copy_details`: the shell shows its sign-in web view and, once
signed in, opens `source` again.

A `notice {text}` event is a one-line message for a toast. The session queues
one when the engine accepts:

| Command | Notice |
|---|---|
| `set_volume`, `nudge_volume`, `toggle_mute`, `set_mute` | `Volume 85%` (the volume readout), or `Muted` at 0 % or under libmpv's mute flag |
| `set_speed` | `Speed 1.25×` |
| `set_subtitle_delay` | `Subtitle delay: +250 ms` (`subtitle_delay::format_label`) |
| `select_track` | `Audio: <name>`, `Subtitles: <name>` (`track_label::primary_track_name`), `Audio off`, `Subtitles off` |
| `seek` with `relative` mode | where it lands (`seek_readout::format_readout`: `01:40`) |

It also queues `Resumed at 12:34` with the history's `resumed` event, `Added to
Up Next` for a playlist `queue` in `append` mode that was `applied`, `Plays
next` for an applied `queue` in `play_next` mode or `play_next`, and `Nothing
playable was found` with the `nothing_playable` error of an open whose folders
and playlist files held nothing to play. Remembered per-file settings that an
open restores are not announced.

Every `load_failed` error is shown by the `failed` card for the current source,
and every `nothing_playable` error by that notice. A shell can leave both kinds
out of its own messages and show the other kinds.

The documents are pinned by `rust/crates/okp-session/fixtures/status/`.

## Playlist

The session owns the playlist: Up Next, what plays after the current item, and
the edits a shell offers. A playlist command is
`{"schema_version":1,"command":{"playlist":{"action":{...}}}}`; indexes count
from 0 in the order of the playlist's `items`.

| Action | Effect | Reply |
|---|---|---|
| `open_saved {sources, index, youtube_titles?}` | play the selected occurrence in a saved queue, in the exact given order, without folder expansion or deduplication. Reject the entire request if the index or any source is invalid | the open's reply |
| `open_title {source, resume_from?}` | one chosen title without implicitly queuing its directory, with an optional start in seconds. M3U files retain playlist handling | the open's reply |
| `open {sources, subtitles?}` | replaces the playlist; see Opening below | the open's reply, `applied` while folders or a playlist file are read, `no_op` when nothing is playable |
| `next {}`, `previous {}` | one playable step in play order, wrapping at both ends whatever the repeat mode | the open's reply; `no_op` without another playable item |
| `jump {index}` | plays that item (the current one restarts) | the open's reply; `no_op` out of range |
| `queue {sources, mode}` | `append` or `play_next` around the current item; only media files and plain `http`/`https` URLs, each once | `applied`; `no_op` when nothing new is queueable; `rejected`/`no_active_media` without media |
| `play_next {index}`, `move {from, to}`, `remove {index}`, `clear_queue {}` | queue edits; the current item is removed only while it waits for Play with nothing open, and the next one waits in its place | `applied`, or `no_op` when nothing changed |
| `library_changed {change}` | the shell says that the Jellyfin library has a new `policy`, that a `private_session` was switched or that the viewer `signed_out`, before it tells the library; the session decides which rows stay and closes a film that may not play on | `applied`, or `no_op` when nothing changed |
| `set_repeat {mode}` | `off`, `one` or `all` | `applied` or `no_op` |
| `set_shuffle {enabled, seed}` | shuffles the play order with the current item first; a `seed` makes it reproducible | `applied` or `no_op` |

An item the playlist plays is opened exactly like an `open` command, so the
reply and the snapshot are the same as for one. `applied` means the session
carried the command out itself and nothing reached libmpv yet.

Opening:

- One local media file, through `open` or a playlist `open`, plays at once and
  is alone in the playlist while its folder is listed on a scan thread. When
  the listing finishes, the folder's media (by extension) fill in, in natural
  order of their file names, with anything queued meanwhile after them.
  An `open` of the local file whose failure is shown, without a start or
  tracks, is Retry: when the file is alone in the playlist it stays alone,
  unless it was opened with its folder and that has not been read yet, as
  when its drive was away. Then the folder is listed again.
- Several sources play in the given order, without repeats; a folder expands to
  its media in natural order. A subtitle is not media. An `.m3u`/`.m3u8` file
  counts only when nothing else is media: its entries play in document order,
  relative entries resolved against the playlist file's folder.
- Folders and playlist files are read on a scan thread too. The reply is
  `applied`; the first item opens when the read finishes, and an `error` event
  (`nothing_playable`, no `request_id`) reports a read that found nothing
  playable. Whatever was loaded before goes on playing, so a shell reports it
  without treating the current media as failed.
- While an open's folders and playlist files are read, the playlist it
  replaces stays. `jump`, `next` and `previous` play from it and drop the
  read. Sources queued meanwhile show in it at once and follow the opened
  items when the read finishes, unless they were removed again. `play_next`,
  `move`, `remove` and `clear_queue` change only the playlist being replaced;
  repeat and shuffle carry over.
- A newer open or a `close` supersedes a read in flight: it is cancelled, and
  whatever it reports is dropped. A listing reads at most 20,000 directory
  entries; a bigger folder is not listed.
- A URL source is played as given; nothing resolves it yet.

When the current item reaches its end without an error, the next item in play
order plays (`repeat` `all` wraps to the first), and `one` restarts the same
item. An end while a folder or playlist file is being read waits for the read:
after a folder listing, the next item comes from the filled-in playlist; after
an open's read, its first item plays, or the old playlist goes on if the read
found nothing playable. An open or a `close` in the meantime cancels the
advance. A plain `open` of anything other than a local media file makes a
one-item playlist (libmpv is handed the source as it is, so folders and
playlist files belong in a playlist `open`); `close` empties it.

The query `{"schema_version":1,"query":{"playlist":{}}}` answers
`result.playlist.playlist`: `items` (`source`, `title`), `current_index`,
`repeat`, `shuffle`, and `scanning` (a folder or playlist file is being read).
The optional `next_index` and `previous_index` are the playable transport
targets in that same list. An absent index means its step is unavailable.
When a standalone YouTube playlist was opened, the optional `original_url` is
the canonical playlist page. It survives queue edits and track changes until
the next replacement or close.

### Normal relaunch

These top-level commands opt the primary macOS session into a one-launch
handoff. They use the existing command envelope and playlist events.

- Send `close_for_quit {}` once in place of `close {}` on normal exit. It
  captures the primary queue, position, occurrence, repeat, auto-advance
  and actual shuffle order before unloading media. The reply is the close
  result, or `rejected` if save preparation fails or exceeds 1500 ms. The
  disk or server of the current file has half of that time to answer. One that
  says nothing costs no queue: the file at that path at the next launch is
  taken for it. A film that a relaunch brought back and that has not loaded
  yet is saved at the place it was to start. Media still closes. Only the
  session can publish a completed save. When replacing a pending
  document, the previous one stays in place until the replacement commits. A document already claimed on launch is never
  recreated on failure.
- Send `restore_queue {}` once after connecting the shell on an ordinary
  launch. `applied` means the profile document was claimed and validation
  started. `no_op` means there was no eligible restore. A valid current
  file opens with file-local start and pause options. A missing, changed
  or invalid file leaves the session idle. A file on a drive that is not
  connected leaves it idle too, and the document stays for the next
  launch. No other entry is tried.
- Send `play_on {"pressed": "…"}` right before `restore_queue` when an installer
  started the shell with `--play-on=…`, with the value as it came: whole seconds
  since 1970, the time at which the viewer agreed to the update while the film
  was playing. `applied` means that the film goes on once it is back, paused, at
  its place, within a minute of that time. `no_op` means that it stays paused.
  Every other command that the viewer could have given ends it, so a shell sends
  its own set-up before. The rule is `okp_core::play_on`.
- Send `discard_queue_resume {}` for an explicit launch, even when the shell
  rejects the file before sending an open command. New opens, handoffs,
  Close Media and privacy changes also cancel a pending read.

Linux update launchers may pass `--play-on=<unix-seconds>` to a replacement
build that supports it, using the time the viewer agreed to install while the
film was playing. A launcher supporting rollback or downgrade should omit the
flag unless it knows the replacement supports it. Older Linux builds can
interpret a switch-only launch as an explicit open and skip restoring the queue
(#1960). A restart without the flag restores the saved queue paused.

Jellyfin rows are saved as references without a grant, so they need a client
that is signed in to the same profile. Call `okp_session_set_jellyfin(session,
client)` when that client is ready, and also when it is known to be signed out.
The call may come before or after `restore_queue`:

- A queue whose current row is a Jellyfin item waits, saved, until the call.
  It then opens paused like any other queue.
- Any other queue restores at once with its Jellyfin rows unavailable. The call
  makes them playable in place and does not touch playback.
- If the client refuses the current row (signed out, another profile, item
  gone), nothing opens. The other rows appear in Up Next, and the saved queue
  stays for a later launch until something else plays.

A shell with a playlist and an engine of its own has no session to do this. It
uses `okp_core::queue_handoff`, which follows the same rules over the same
document: the Linux shell directly, the Windows shell through the
`okp_queue_resume_*` functions. Those need no `live-mpv`. The shell passes
one JSON request at a time to `okp_queue_resume_request(handle, request)`:

- `{"op":"launch","configDir":"...","explicit":false,"private":false,"resume":true}`
  once at the start. With `explicit` or without `resume` the saved queue is
  dropped. With `private` it is neither read nor dropped.
- `{"op":"ready"}` when the engine can take media, then `{"op":"take"}` for as
  long as the reply says `"reading":true`. The reply's `queue` has `items`,
  `index`, `repeat`, `autoAdvance` and `order`. The shell opens the current item
  paused at the reply's `position`. With `"waits":true` that item is a Jellyfin
  title: the shell shows the queue and loads nothing yet.
- `{"op":"rows","queue":{...},"profile":"..."}` when an account is there. The
  reply's `sources` go into a `prepareplaylist` request; none means that no row
  waits for this account. `only` asks for one row, and `earlier` lists the profiles
  the same sign-in had under another content policy. `{"op":"answered","queue":{...},"streams":[...]}` with
  the activated streams and the queue as it is now returns `rows`, each with the
  `row` to replace by `stream`, and `start` when the current one loads now, paused
  at that second.
- `{"op":"restoring","row":"...","position":77.5}` when a Jellyfin row loads or
  waits on screen again, so that a quit before it has loaded keeps the place.
- `{"op":"setAside"}` before a song opens over a queue that waits, which the shell
  parks. The queue stays on disk until `restoring` shows it again.
- `{"op":"cancel"}` when anything else opens or closes, and
  `{"op":"discardUnread"}` when History is cleared or loses an entry, or
  `{"op":"discardKept"}` when the queue that waits holds that entry.
- `{"op":"leaveUnread"}` when something was chosen that may open nothing: a queue
  still being read does not come back in this process, and stays on disk until
  something opens, as one that waits does.
- `{"op":"fileLeft","path":"..."}` when a file went to the Recycle Bin: a queue on
  disk that was not shown, or that waits, loses only its rows. No `discardUnread`
  or `discardKept` follows for the entry that leaves History with it. A shell
  that does not know this request sends those, and the whole queue goes, as before.
- `{"op":"openedFilm","stream":"..."}` when a film opened from the library, so that a
  quit can name it also when its address was withdrawn while it played on.
- `{"op":"setPrivate","private":true}` when the private session is switched.
- `{"op":"quit","queue":{...},"playing":true,"position":77.5,"private":false,"resume":true,"graceMs":1500}`
  when the window closes, then `{"op":"finish"}`, the only step that waits, and
  only until the grace period is over. `queue` is null when it must not come
  back: it was played in a private session or holds something the viewer
  removed from History.

Both shells keep Jellyfin rows as unavailable rows until the account is there. A
queue whose current item is from Jellyfin has a document of its own,
`queue-resume-jellyfin.json`, and stays there until it starts or something else opens.

A document whose queue was not shown yet follows one rule on every platform. It is
taken away when its queue is shown, before anything of it opens. Until then it stays
through a quit, a crash, a private session, a choice that opened nothing, a disk that
is silent or fails, and another program that holds the document. It goes when something
else opens outside of a private session, when History is cleared or loses an entry of
it, and when Resume is switched off.

The bounded `queue-resume.json` document lives in the configuration directory.
Local files are stored without `..`: the save names each one by the folder it
really leads to, and a document that contains `..` is dropped when it is read.
Local-only queues keep the v1 format. A v2 queue can also contain public
YouTube video pages before or after the current **local file**. In the
`paths` array, local paths stay strings and each video is a single
`{"youtube_id":"SameVideo01"}` object. Only an unambiguous video page
qualifies. Share parameters (`si`, `list`, `index`, `feature`, `start`, `t`)
are discarded. Unknown parameters, credentials, stream URLs, Jellyfin
grants and unexpanded playlists invalidate the entire handoff.

Restoring a video row constructs the canonical watch page without fetching
it. Up Next reuses visible titles from this profile's History by video ID.
Resolution waits until playback reaches that row. A current video
cannot be staged this way because opening a URL initiates resolution or
cached playback immediately. No handoff is saved in that case. A document
selecting a video or containing any invalid row is consumed without opening
a replacement. Passive restoration leaves History unchanged until Play.

Private mode and disabled Resume prevent automatic capture and restore.
Leaving Private, clearing History or forgetting a queued source inhibits
capture until a new public queue opens. Guest navigation cannot record
items in History. The playlist query and change event include `guest: true` while
the rows still belong to that private session, so shells can suppress system
recents even after the toggle goes off. The field is absent for public rows.
Saved playlists and the independent Music session are separate.

### Saved playlists

For `open_saved`, omit `youtube_titles` or send an empty array for the
default labels. A nonempty array must have one entry per source, with
`null` for non-YouTube rows. Only canonical YouTube pages can take a saved
title. Each valid label follows its own occurrence through queue edits,
even when a page repeats. Unsafe labels and labels for other sources are
ignored. Jellyfin titles always come from the current authenticated grant.

`okp_playlist_library_request` performs one operation against the application
profile on a worker thread. `load` returns the saved records. `saveOriginal`
stores a canonical YouTube playlist page. `saveSnapshot` stores the visible
order, duplicates, labels and stable media identities. `replaceSnapshot`,
`rename` and `remove` apply only to the specified UUID. A single unsuitable
entry rejects the whole save: `refusedEntries` returns the positions of such
entries, so that the shell can name them first. The shell calls these operations
only outside private sessions. A profile or visibility change invalidates
Jellyfin playback grants and hides playlists bound to another scope.

Use a new `okp_playlist_preview_new` handle for each read-only preview of an
original. Run `okp_playlist_preview_request` off the UI thread. The caller can
request cancellation with `okp_playlist_preview_cancel` and must wait for
both calls to finish before `okp_playlist_preview_free`. Free returned strings
with `okp_string_free`. Explicit playback resolves the original again.

A shell that runs yt-dlp itself opens a playlist with `okp_youtube_playlist_page`,
which gives the canonical address of a playlist page, or null for any other
address, and `okp_youtube_playlist_request`, which reads its title and videos
with one of the programs the shell names. It uses the same single-use handle and
the same cancellation as the preview. Each video resolves when it is reached.

`queue_view {}` projects the same playlist for the Up Next panel. It returns
`rows` in playlist identity order, `current_index` for the pinned card, a
`heading` for multiple items, and `scanning`. A row carries its playlist
`index`, `source`, display `title`, `state` (`current`, `next`, `behind`,
or `upcoming`) and `can_play_next`. If the saved Jellyfin item or its pinned
edition is missing, the row also carries an optional `unavailable_reason`.
The next badge and automatic playback both skip these rows in play order.
Keep the row in place and send `jump` with its original index to retry, even
when it is current. The decoder rechecks visibility and the exact edition
before playback. A single playable item has no heading. A single unavailable
item keeps its heading so that the retry action remains accessible.

## Subtitles of YouTube

YouTube names the subtitles of a video when it opens. They are no tracks of the engine before the
viewer chooses one, so a shell lists them below the tracks.

```json
{"schema_version":1,"query":{"captions":{}}}
{"schema_version":1,"result":{"captions":{"captions":[{"language":"ru","automatic":true,"label":"Русский · YouTube, automatic","state":"offered"}]}}}
{"schema_version":1,"command":{"select_caption":{"language":"ru","automatic":true}}}
```

- `label` is the whole text of the row. `automatic` ones were recognized by YouTube from the sound.
  Its translations are not listed.
- `state` is `offered`, `loading` or `failed`; a failed one has a `message` for the viewer. The command
  tries it again.
- `select_caption` reads the text. The subtitles that were on stay until it is there. Then it is an
  external track with the same name, selected, and no longer in this list. `select_track` for a subtitle
  and `add_subtitle` end the wait: the later choice counts.
- `{"captions_changed":{}}` says that the list or a state changed: query again.
- The text is in a temporary file that goes with the video. Nothing else is written down. For a video that
  plays from a saved copy the list is asked for in the background, but not in a private session.

## Chapter previews

A shell can render `chapters {}` immediately with titles and seek times.
When a URL's Chapters pane is visible and has chapters or interval markers,
request the current preview data separately.

```json
{"schema_version":1,"query":{"chapter_frames":{}}}
```

An empty reply is normal while previews are loading or unavailable.

```json
{"schema_version":1,"result":{"chapter_frames":{"replay_path":null,"frames":[]}}}
```

- `frames` contains zero or more `{time, jpeg}` objects. Match `time` in seconds
  to the chapter start, rounded to milliseconds. The base64-encoded JPEG may
  show a slightly later sample within the chapter to skip an opening fade.
  Keep the original chapter time for seeking. On demand the session fetches
  YouTube storyboard sheets in the background. The sheet addresses stay
  inside the resolver and the derived images stay in memory.
- `replay_path` is the absolute path to a completed local replay matching the
  active URL and format, or `null`. Decode precise frames from this file off
  the UI thread. Reading the path leaves the playing source, cache recency
  and pin count unchanged. The file can disappear after the query. If it
  does, retain any available storyboard image or show the text alone.
- Refresh on `{"chapter_frames_changed":{}}` while the pane is open and when
  reopening it. This event covers new storyboard images, replay completion,
  cache invalidation and privacy changes. Download progress alone needs no
  preview refresh. The reply is a complete set of available images for the
  current source, so a shell can update rows in place.
- Discard images and pending decodes on source change or entry into Private
  Session. The session returns an empty reply during Private Session, for
  live streams, for local files and outside playing or paused playback.
  After leaving Private Session on the same page, a new query can request
  fresh images using storyboard metadata from before the switch. Changing
  the source also discards that metadata. Shells can decode local files
  directly. Never save URL previews to the persistent bookmark cache.

## Opening files

Two queries tell a shell what to offer and what opened files do, with
okp-core's `media_formats` rules, so a shell keeps no extension lists. Neither
reads the filesystem.

- `open_formats {}` answers `result.open_formats.formats`: `video`, `audio`,
  `subtitle` and `playlist` (`m3u`, `m3u8`), each a list of lowercase
  extensions without the dot, for an open panel's filter.
- `open_paths {paths, folders}` answers `result.open_paths.plan` for local
  paths from an open panel, a drop onto the window or the system's open
  events. `folders` (optional, empty when left out) lists those of `paths` the
  shell knows are folders, from their file URLs; the session cannot tell
  without reading the filesystem.
  - `open {sources, subtitles?}`: the media files (by okp-core's rules), M3U files and
    folders among the paths, as local sources in the given order and each once.
    The shell sends them as a playlist `open` (see Playlist), which plays media
    files, lists folders and reads M3U files on its scan thread. `subtitles`,
    omitted when empty, preserves the selected subtitle paths in order, each once.
    The shell passes them through in the playlist `open`. The session owns them
    across folder/M3U resolution and adds them only after the first chosen media
    has loaded. Replacement, close, resolution failure or load failure discards
    them; auto-advance never adds them to a later item. Other files are left out.
  - `add_subtitles {paths}`: no media file, M3U file or folder was given, but
    subtitle files were, and media is `playing` or `paused`: they belong to that
    media.
  - `nothing {}`: nothing of the above. A document, an archive or a path not
    known as a folder opens nothing, so it never replaces what plays.

- `open_url_state {}` answers `result.open_url_state.state`: `{yt_dlp_available, yt_dlp_hint, placeholder}`. Reports whether a user-installed `yt-dlp` binary is available on this host, along with core's up-front hint copy and placeholder text.
- `plan_open_url {text}` answers `result.open_url_plan.plan` without touching active playback:
  - `play_direct {url}`: a canonical direct stream URL ready to open directly.
  - `play_resolved {url}`: a canonical YouTube or X/Twitter page URL when `yt-dlp` is available.
  - `tooling_missing {url, message}`: a page URL that needs `yt-dlp`, which is not available on this host.
  - `invalid {message}`: empty or unplayable text (`Enter a valid stream URL`).
- `configure_url_resolver {mode, executable?, timeout_ms?}` configures how this session discovers `yt-dlp` (`system`, `missing`, or `executable` with an explicit executable path) and the bounded resolution timeout, replying `applied {}` or `rejected`. In `system` mode the player's own `yt-dlp` copy, once installed, wins over `PATH`; an explicit `executable` wins over both.

The documents are pinned by `rust/crates/okp-session/fixtures/open/`.

### YouTube accounts and playback recovery

A shell with a player-owned sign-in sends `youtube_access {action: {account: {connected: true}}}`
after configuration and before playback when the user has authorized the sign-in
for playback. On sign-out it sends `connected: false` before clearing the store.
The resolver selects the account before public playback, only for eligible
YouTube HTTPS video links and the managed extractor outside Private.
The managed extractor includes the trusted legacy single-file installation.
An external extractor receives no player-owned credentials. A host refusal
of an already resolved audio or video URL reopens the page at most once,
with the same active connection and current position. A change of connection,
Private access or a missing sign-in ends that retry. Account refusal during
extraction never starts guest recovery.
The user may extend a legacy recovery-only grant without re-entering credentials.
A browser or file selected for recovery does not grant this permission.

Without a connected account, when YouTube answers a page with "Sign in to confirm you're not a bot", the
session walks `okp_core::youtube_access`'s chain itself: yt-dlp's own clients,
then alternative player clients, then a PO token, then the player's own
YouTube sign-in. Only the last two need the shell, and only a shell that said
so with `youtube_access {action: {configure: {web_view: true, managed_yt_dlp}}}`
is asked. `managed_yt_dlp: true` makes the session keep its own `yt-dlp` copy
and its own Deno (the JavaScript runtime yt-dlp needs for YouTube) in the data
directory, checked daily and after a bot wall. The managed macOS directory
release gets `--js-runtimes deno:<path>` on the first YouTube run when Deno
is installed. Other installations keep a plain first run and add Deno on
retry. A resolved YouTube
stream is probed with one small ranged request, and a 403, 410 or 429 counts
as the bot wall, so the chain goes on instead of handing libmpv a stream
YouTube will refuse. Every action
replies `applied {}`, or `rejected` for a malformed token.

The session asks with `youtube_access {event}` events, and the source stays
`opening` until the shell answers (up to 45 s for recovery, 10 s for connected playback):

| Event | The shell answers |
|---|---|
| `mint_po_token {video_id}` | `po_token {video_id, visitor_data?, content_token, session_token?, lifetime_seconds}` with a token minted in a guest web view, or `po_token_unavailable {video_id}` |
| `account_cookies {generation}` | `account_cookies {generation, cookies}` for the requested open only. An empty list means no current sign-in. The shell retries an empty read once. An empty reply allows signed-out playback for the first open only. Timeout after 10 s fails the open. The shell never presents a login window for this request. |
| `export_cookies {}` | `cookies {cookies}`: its own sign-in store's youtube.com and google.com cookies, `[]` when not signed in. Never sent during a Private session; cookies that arrive in one are not used |
| `cookies_rotated {cookies}` | nothing: it writes them back to its sign-in store, which stays the source of truth |

A cookie is `{name, value, domain, path, secure, http_only, expires?}`
(`expires` in Unix seconds, absent for a session cookie). The session keeps PO
tokens in memory for at most six hours and cookies only for the one resolve,
in a 0600 temporary file it deletes afterwards. If every step fails the card
says what was tried, never yt-dlp's own text.

The documents are pinned by `rust/crates/okp-session/fixtures/youtube_access/`.

## Clip audio and SDR rendering

The original `clip_export` action `start` keeps its existing shape and uses the
first embedded audio track if present. The new `start_with_audio` action takes
the same `start_seconds`, `end_seconds`, `format`, and `destination` plus a
required `audio` value of `original` or `muted`. GIFs are always silent.

For asynchronous save dialogs use `start_for_source` with the same fields
as `start_with_audio` plus the `source_generation` from the clip view when
the user chose the range. The session rejects the command if playback moved
to a different source while choosing the destination. The generation of a
seek preview is independent and cannot identify an export. Exported clips
omit source metadata and chapters.

Use `render {source_generation, start_seconds, end_seconds, edits, output}`
for a comparison or edited MP4. Read the generation and optional `frame_steps`
from the current view. Steps follow the nominal frame rate. `edits` specifies
`look` (neutral, warm, cool, custom), optional `cube_path`, optional
`portrait_position` (0–100) and `assume_untagged` (default false). FFprobe
checks the first video stream. Limited-range BT.2020nc 10-bit HEVC HLG
(including a compatible Dolby Vision 8.4 base layer) is tone mapped to SDR
before applying a look. Both comparison images use that SDR conversion.
MP4 with no look also maps supported HLG when ffprobe is available. This
does not preserve Dolby Vision metadata. Other HDR profiles and conflicting
editing tags are refused. Only
untagged 8-bit YUV can use the explicit limited-range Rec.709 assumption.
`output` is either `{"preview":{}}` or `{"file":{"destination":"…","audio":"muted"}}`.
The preview reply is `preview_started {job_id}`. Use the completed view's
temporary `preview_path` for that job only and discard it on dismissal or
job replacement. A preview never writes the final destination.

An evaluated selection can include `evaluated_start_label` and
`evaluated_end_label`. These are editable timecodes for the proposed bounds,
including ranges that still need adjustment. Use `range_ready` for validation.

A live Jellyfin Direct Play reader for the main edition can also be a clip
source. The worker checks the item's authenticated Download endpoint using
a one-byte range (Jellyfin can log a download), checks the original length
and reads the index and required media ranges into a private temporary file.
No authorization header or stream URL goes to FFmpeg. Small files up to
64 MiB are staged in full. Larger selections are limited to 1 GiB of
transfer per job. Closing the source or signing out revokes access.
Generic network sources remain ineligible.

## Local folder catalogue

`okp_local_catalog_new(config_dir)` opens a handle for one absolute profile
configuration directory. It starts in private mode. Use
`okp_local_catalog_set_private` on each privacy transition and discard replies
from older sessions. Serialize blocking `okp_local_catalog_request` calls on
a worker queue. Release replies with `okp_string_free` and the idle handle
with `okp_local_catalog_free`. These functions need no `live-mpv`. Request and response documents contain local
paths and should stay out of logs.

Each request has an `action`. After the user chooses a directory and answers
the online metadata question, send `add {path, online}`. Use `permission
{path, online}` to change that grant and `remove {path}` to disconnect it.
Only folder grants persist in `library-folders.json`. Removing a folder leaves
its files and playback history intact. These actions and `scan` return
`folders`, `items` and a `partial` flag. An unavailable grant remains listed.
Scans skip hidden entries and symbolic links. A scan visits at most 250,000
directory entries and lists at most 20,000 videos across 64 folders.
Before playing or queueing a result, revalidate it with `check {path}`.
Only `scan` and `check` are available in a private session.

File names and matching NFO sidecars can suggest types, titles and years.
An optional `filmHint` groups possible editions on a detail card by title
and year. Keep the independent sources and positions even when hints agree.
Only a verified comparison can establish byte identity.

Scanning makes no provider requests. When `lookupTitle` is present, show
that suggestion before sending `details {path}` on user action. Cinemeta
receives the proposed title. The year is checked locally. MetaHub receives
the matched catalogue ID for artwork. Paths, sidecars and video data stay
on the device. A successful reply includes `details.overview`, `details.cast`
and optionally a base64 JPEG in `details.poster`.

## Jellyfin catalogue and Direct Play

The separate blocking `okp_jellyfin_new/request/free` interface owns the
signed-in client. Serialize calls per client on a worker queue, release each JSON
reply with `okp_string_free` and never log either document. Requests use an
`action` tag. Sign in via `connect` (server) then `poll` while the response
contains a code, or `login` (server, username, password). Both default to
HTTPS for a bare host, preserving an optional port and base path. A failed
HTTPS connection never triggers a retry over HTTP. An explicit
`allow_lan_http: true` on Quick Connect permits an unencrypted private IPv4
literal. Login requires HTTPS except on loopback. Never store passwords,
pairing codes, pairing secrets, or authentication replies.

### Remembering a sign-in

After a successful non-private `visibility` request, a shell with permission
to remember this sign-in can send `credential`. This is the only reply
containing a secure-store record. It returns the original HTTPS `server`
and an opaque `credential` string. Both password and Quick Connect logins
support this operation when the server supplies stable server and user IDs.
HTTP sessions and unidentified accounts remain in memory only. Treat the
record as a bearer token. Only put the pair in a per-profile OS credential
store, such as the macOS login Keychain. Never log the request or response,
write them to preferences or history, or transfer them to another device.
A locked store must not prevent a one-session sign-in.

On a signed-out client send `restore` with the exact stored `server` and
`credential`. Optional `route` and `hint` have the same meaning as at login.
The core checks the origin, port and base path, verifies the server UUID
via unauthenticated `/System/Info/Public` over TLS and uses the original
device ID and token for `/Users/Me`. The account ID must match. A successful
reply has the same form as a normal sign-in. Apply a fresh `visibility`
policy before browsing. The core blocks catalogue access until it succeeds.

On `serverChanged: true` check the address and request a fresh sign-in.
On `expired: true` discard the saved grant for this account and sign in
again. Retain the grant through network failures and allow retry. Explicit
sign-out invalidates the local record even when remote `logout` fails.
Use `disconnect` to drop the local client without revoking the device on
the server, for example to cancel an in-flight restore when entering a
private session. An already open profile can stay connected in memory
after applying a fresh private `visibility` policy. That policy suppresses
history and credential export. Never load or change the saved sign-in
from a private session.

### Pairing and address hints

While pairing, `connect` and `poll` return `code` as a string and
`quickConnectURL` for the selected server's Jellyfin Web confirmation form.
Keep them together, replace them on code changes and discard both on cancel,
failure or sign-in. Open the URL only on explicit request. Its fragment
prefills the code. The user still authorizes the device in Jellyfin Web.
An independent random query value requests a fresh document for each new
code because Web initializes the field only when the form mounts. The URL
may appear in browser history. Never log or persist it in the player.

On successful direct HTTPS login a single private IPv4 DNS answer may
produce an optional opaque `hint`. The Mac shell may return it on the next
`connect` or `login` through this in-process API only. Outside private sessions,
it keeps one record in app caches and removes it on explicit sign-out. The
record contains a SHA-256 digest of the hostname and effective port, an IP
and a timestamp. It is not a credential and is never sent to a server.
Only a failed lookup for the same HTTPS origin can use a hint under seven
days old. DNS is retried after 30 seconds. A connection or TLS failure
does not trigger this path. It never replaces the URL, HTTP Host, SNI or
certificate name and is disabled for configured proxies.

The Mac client applies `{"action":"visibility","show_adult":false,"private_libraries":[],"libraries":true}`
after sign-in and before requesting a shelf. The optional local file
`jellyfin-private-libraries.json` in the profile config directory supplies the
array of library UUIDs. Never include these identifiers in distributed builds.
The optional `libraries` flag requests the current user's ordered `/UserViews`
as `libraries`. Each row contains `id`, `title`, `kind`, `folder` and an optional
`collection`. Use the ID for navigation. Names and collection types may repeat.
Refresh Library rebuilds the snapshot. With restrictions the core checks
membership on demand using scoped listings and `/Items/{id}/Ancestors`.
No recursive inventory is required. Unverified links stay hidden.
Only matching rows can reach a shelf, artwork, discovery or a new Play.
An exact, case-insensitive Adult or XXX tag, genre or rating also hides a row.
Age ratings such as R and 18+ do not trigger this filter. Enabling the switch
reveals what the signed-in user may already access until sign-out or quit.
It does not grant additional rights. Use server permissions for parental controls.
Changing the policy invalidates pending handoffs and the catalogue, including
on failure. Drop stale shell results and images before requesting the change.
When hiding content again, close the active Direct Play in the shell.

To open a library, send `{"action":"children","root":"…","parent":"…","offset":0}`
with its UUID in both fields. For a nested folder keep `root` and pass the
folder's issued ID as `parent`. Each request reads one nonrecursive page
of up to 36 server rows. Follow the returned `nextOffset` on demand until
null, including when filtering leaves `entries` empty. Storage folders may
have different UUIDs from user views. Never substitute a storage parent
from a response for the ID of a displayed node.

Entries use the library row fields. Music rows can carry `artists`, `number`
and `duration` in seconds. Only rows with a nested `video` supply a video
card for the existing details and playback actions. Private browsing requests
no user data and strips playback marks even if the server includes them.
On `accessDenied: true` drop the tree and its selection, apply the returned
`queued` list and request a fresh visibility snapshot before navigating again.
Invalidate all outstanding pages and controls when changing profiles or
privacy settings. A reply from an older snapshot must never restore a page.

After a `user` reply, request `resume`, `recent` or `search` (query) for up to 36
items. For the complete movie shelf, request `movies` with a zero-based
`offset` divisible by 36. Follow `page.previous` and `page.next` until null.
`page.first`, `page.last` and `page.total` describe server rows. Requesting
individual movies expands box sets without changing the user's server settings.
`artworks` accepts up to six IDs in `ids` and returns JPEGs encoded in
base64 under `images`. Unavailable images may be absent. On `expired: true`
discard the previous screen. `logout` drops local state, stops further reads
and attempts remote sign-out. Keep the client alive during Direct Play. The
shell should close the active Direct Play source on sign-out, as the engine
may still hold decoded frames. Playback reporting defaults to off.

### Profile-bound viewing

The optional `visibility.viewing` object supplies the native profile's
`directory` and `retention_days` (zero means forever). A stable identity
requires the authenticated origin, server UUID and user UUID. Missing IDs
disable viewing history and consent for that connection. The return flags
`viewing`, `writable` and `sync` describe this profile. The sidecar stores
edition stamps, item UUIDs, positions, dates, completion and opt-in state.
It never stores a transport location, credential, title, image or file path.
An unreadable sidecar is left intact. A change of login, visibility or
privacy drops pending comparisons, playback grants and queued editions.

Optional `viewing.data_directory` points to the native profile's data directory.
Outside private sessions the Home projection reads `remote_dismissals`
from its `history.json`. Shelf dismissals apply to a movie or series,
history dismissals to one item. An old server Resume row cannot undo a
dismissal. Undo or a newer viewing can bring the title back.

Replies to browse requests for `resume` and `recent`, and to `history`,
carry `home` with two lists: `continuing`, newest first, and `recent`. The
newest mark of a title decides, whether it was made here or on the server.
A title with several editions (`multiple`) follows these rules:

- A place kept on this computer belongs to one edition. The row has that
  place, its `duration` and an opaque `edition`. To go on there, send
  `play {id, edition}` with the value from the row. The reply has the
  `version` it found and `resumeAt`. If the server no longer has that
  edition, the reply is the usual list of `versions`.
- The server keeps one mark for all editions. A title that only the server
  knows, or that was watched elsewhere later, is listed in `continuing`
  without `edition`. Its `position` is the server's mark for the title as a
  whole. Never name an edition for it or offer to resume there: send `play`
  without `edition` and let the viewer choose. The chosen edition starts at
  the place kept here for that very edition, or at the beginning.
- A title that was watched to the end here is not in `continuing`. In
  `recent` it is `played` and has no place, whatever older mark the server
  still has.

Optional `viewing.cache_directory` enables a separate cache of primary JPEG
thumbnails (up to 128 MiB and 2,048 files). Each lookup requires a current
catalogue grant, a verified profile, and a matching server, account, item and
image version. Browse rows expose the opaque version as `artworkTag`. Without
a tag, or during a private session, the core bypasses this disk cache.
Thumbnails cannot restore catalogue rows or grant playback access.

Pass `private_session: true` with visibility before browsing in a guest
session. Suppress history and resume requests, clear the old projection
immediately and disregard late replies. The core requests no user data
for private browsing, redacts unexpected user data from response rows,
disables reporting and grants no saved playback point. Never display
previously decoded artwork or send observations for an old reader.
A new `visibility` ends queued songs. When songs of the guest session still
play after it, `keepviewing {viewing}` takes the same `viewing` object and
keeps local viewing state again under the policy in force. Nothing open or
queued ends, and a film of the guest session is still not observed.

After visibility succeeds, `history` reads up to 288 recent server items
ordered by DatePlayed. It includes only valid dated UserData or a real
local observation for an item that is still visible. The local sidecar
retains at most 288 edition marks. Unknown devices and missing play events
remain unknown. `remoteID` and `seriesID` are opaque, profile-scoped keys.
`nextEpisode` rows are suggestions for Continue, excluded from the timeline.
`following {id}` checks an actual local completion and Jellyfin's ordered
episode list. Offer the next visible, unplayed episode only on user action.
`retainviewing {days}` prunes local marks. `clearviewing` clears the local
marks and bindings without editing Jellyfin. The History session separately
tracks dismissals of dated remote rows.
If a search is open, `history` and `clearviewing` may also return
`searchItems`, the same ordered search results with refreshed viewing
badges. Discard this projection if the active account or results changed.

The `observe` action takes only the current `stream`, `position` and
`duration` in seconds, and `playing`, `stopped` and `finished` flags.
The authenticated client already knows the target. It checkpoints playing
media locally and consumes the grant at stop. A brief rewind retains
`previewFrom` separately. Only an explicit `consent {enabled: true}`
arms future single-original playback for a stop report. On stop, recheck
the original size, runtime, source revision and current UserData. Suppress
the report for a change or ambiguity. There is no offline write queue.
A checkpoint that could not be saved returns `error` with `watching: true`:
keep sending samples, a later one saves the place. An `error` without
`watching` ends the tracking of that stream.
The stop endpoint and its preceding reads are separate requests. Jellyfin
does not guarantee an atomic conditional update.

A request that waits for a server must not hold up a place. Pass every
request, not only `observe`, to `okp_jellyfin_ahead(client, request)` first,
one after another in the order they are made, and send them on in the same
order. It waits for the disk and never for a server, may overlap
`okp_jellyfin_request`, and does not belong on the UI thread:

- Null: send the request unchanged.
- A reply without `ask`: that is the final reply, and nothing is sent. An
  `observe` is answered like this once its place is on disk, or with the
  `error` of a write that failed.
- `ask`: add the number to the same request as `ask` and send it. The reply to
  that request counts. With `saved: true` beside it, the place is on disk and
  only the server is still to hear of it.

An `observe` has to ask while an earlier one of its film does, for a film the
server has not answered for yet or whose content policy has changed, for an
`okpverified://` copy, and behind a `visibility`, `connect`, `login`,
`disconnect`, `logout`, `clearviewing` or `retainviewing` that is still on its
way. Those always get a number.

`consent {enabled: false}` needs no server. It is on disk when the call
returns, and that reply is final unless the account is already being left.
`consent {enabled: true}` always asks, and does nothing when the viewer has
taken the consent back since.

The numbers go up. When a request with a
number is over, all earlier numbers are over too, so a request that is dropped
after its turn here needs no message. A shell that never calls
`okp_jellyfin_ahead` sends every request as it is.

At a sign-out, and when the viewer goes to another account, what the last account gave
out opens nothing from that moment, also while the client waits for its server. A shell that
sends its requests through `okp_jellyfin_ahead` has nothing to do for that. Any other
calls `okp_jellyfin_sign_out` before `logout`, `disconnect`, `connect` or `login`, and adds the
number it returns as `after` to every `connect`, `login` and `restore` from then on.
What the account still has to save is saved until its request has its turn.

Call `okp_jellyfin_cancel_reports` immediately on sign-out, revocation or
a privacy boundary. It can overlap a blocking client request. The core
checks the reader's grant again after server validation, before sending
a report. Cancellation cannot retract a request already sent. A failed
opt-out can return `revokePending: true`. Show the failure and offer to
retry saving. Sharing remains suspended for that identity in this client,
including across sign-out. Its next visibility configuration retries the
opt-out. A failed disk write cannot guarantee revocation after relaunch.

`lookup {query}` searches the catalogue on an independent shelf.
`queuerow {id, version?, selection?}` is Play Next. It checks the version and
answers `queueStream`, the address of a row. Give that to the session with the
`queue` action and `play_next`: it stands right after what plays, and moves when
the same film is added again. With nothing open it waits for Play, as a YouTube
page does (`waiting_at`), and a quit keeps it so. Play on a title whose server does
not answer opens nothing yet: the playlist says `play_asked`, and the title plays by
itself once it has its address, for a minute from the press. A pause, a close, any
other open, a sign-out and a private session end that. An address like this comes only
from the library in the same process. A link or a phone cannot name one.

The row opens again and again, and each time the server is asked for the film
anew. It ends with the sign-in and with a private session, and when it leaves the
queue. A new content policy looks at it first: a film that is hidden keeps its row,
loses its title and opens nothing, and has both again once a policy allows it. Play
passes over such films when they are in front. The shell takes none of these rows
out by itself: it sends `library_changed`. The tracks of `selection` are kept in
memory with the row and written nowhere.

`enqueue`, `unqueue` and `playqueued` are the older list of the library itself,
at most 100 films in memory. No app uses it any more, and it is going away
(#1830).

To compare one user-selected file, send `verify` with `id`, `version`,
`revision`, local `path`, `confirmed: true` and a separate `report` opt-in.
Continue with `compare {ticket}` until `identical` is returned, or issue
`cancelcompare`. A full byte comparison and a revalidated edition are
required. The resulting `okpverified://` reference is for observations
only. Play the file from the native chooser. A verified path may appear
in this account's in-memory projection while the file remains unchanged.
With `allow_copy: true`, a transport failure can return this `verifiedPath`
and its own edition mark. Accept only a previously selected path.

### Catalogue shelves and streams

For a multi-shelf library, set `browse: true` on every list request. This
retains separate resume, recent, search and movie lists for the signed-in
session. Refreshing one list replaces only its rights. Movie pages accumulate
in offset order until the next zero offset, up to 8192 movies and 32 MiB
of projected metadata. A list request without this flag returns to single-page
mode. Sign-out and expiry discard the catalogue.

Browse responses include `genres`, `favorite`, `played` and `backdrop`.
Request `backdrop` with a known `id` to read a JPEG up to 1024 × 576 under
`images`. Use `discover` to filter the loaded movies locally. The optional
`genre` string, integer release `year`, `filter` (all, unseen, started or favorites), `sort` (title,
year, shortest or shuffle) and integer `seed` select an ordered list.
With shuffle, `keep` moves one eligible ID first and `previous` moves up to
three previous options last. A positive `minutes` restricts the selection
to unfinished movies with a known duration whose remaining time fits.
Movies flagged with multiple originals are excluded from timed picks
because they require a version choice. The result includes
all available genres and distinct release `years` in descending order.
Unknown years are excluded only when filtering by year.
`scopeCounts` maps each filter to its result count
with the year, time and genre kept fixed. `genreCounts` maps each genre to its
count with year, time and filter kept fixed. Both use the same visible, deduplicated
movie set. A movie can belong to more than one genre or filter.
When separate movie entries have matching IMDb and TMDb identifiers (at
least one present, same set on both entries) and year, discovery returns
one card and puts the other entries in its optional `copies` array. Each
entry has its own playback ID and position, and may include a normalized
`container`. The opaque `movieKey` keeps the card stable across progress
updates. Only an individual item's `id` can be used to open or enqueue it.
An item's `multiple` flag still refers to its own media sources.
The macOS Movies shelf requests `sort: "year"` by default (newest release year
first, unknown years last). `title` preserves the library's SortName order.
The home shelf of recent additions uses the server's creation date.
Tonight displays three quick picks or the full matching list from that same
ordered result, preserving the pin and filters when switching presentations.

For Direct Play send `{"action":"play","id":"<item id>"}` for a title in a
retained list. The client reads Jellyfin's
[`PlaybackInfo`](https://repo.jellyfin.org/releases/openapi/stable/jellyfin-openapi-12.4.json)
and accepts finite local originals marked for direct playback. Known FFmpeg
format families such as `mov,mp4,m4a,3gp,3g2,mj2` map to a single safe
extension for the decoder. Multiple
sources return `versions` with `id` and `label`. Ask the viewer to choose,
then repeat `play` with the chosen `version` ID. The client checks the
version against fresh metadata. A matching local edition can return its
own `resumeAt` in seconds. Without that evidence multiple editions start
at zero because the catalogue position is shared by the whole item.
`play` also accepts the `edition` of a listed row in place of a `version`,
see the Home rules above. A `version` wins when both are sent.

Pass the returned `stream` to the normal session `open` as a URL within
60 seconds. Prefer the verified `resumeAt`. Use the catalogue position in
seconds only if no verified point is supplied, `canResume` is true and the
viewer wants to resume. This single-use `okpjellyfin://` reference
works only in-process through libmpv's read-only stream callbacks. It is
excluded from History and the replay cache. To retry, request a fresh stream.
The reader fetches bounded byte ranges of `/Videos/{itemId}/stream` with
`static=true`, the selected `mediaSourceId` and header authorization. It
requires HTTP 206, checks the returned range and size and uses a strong
ETag for If-Range when available. It never follows a redirect or falls back
to transcoding. Repeated reads of recent bytes are served from a bounded
in-memory cache tied to the open stream. The catalogue never asks for a
local file or opens a path received from the server. Opening a file by
drag and drop remains a separate local action with ordinary history rules.

In Get Subtitles outside Private Session, call `okp_jellyfin_subtitles(location, -1)`
with the open Direct Play location. It returns `{"tracks":[{"index":2,"language":"rus"}]}`
from that edition's PlaybackInfo without a network request. An empty list
means there are no eligible external SubRip tracks. An unknown language is
`und`. After the viewer chooses a track, pass its `index` (the Jellyfin stream
index, which can be zero) to the same function on a worker. Rust downloads
only that track from the authenticated origin and returns `{"srt":"…"}` with
the original UTF-8 SRT text, limited to 2 MiB. The shell supplies no server
path, URL or credentials. Null indicates an invalid or unavailable request,
including a closed stream or revoked session. Release each non-null reply
with `okp_string_free`. Never log the location or reply. Discard late results
on dismissal, a source change or a switch into Private Session. Keep the
temporary SRT readable only by its owner for the duration of playback so
subtitle search still works after the panel closes. Delete the copy when
the source changes or the player shuts down.

For a finite Jellyfin Direct Play source the seek worker can issue a read-only
Trickplay request to the same authenticated origin. The first preview selects
the grid for the specific media source via `/Items?ids=…&fields=Trickplay`.
The worker fetches a single JPEG sheet at a time, crops a cell using its
declared interval and returns the ordinary 160×90 BGRx frame through the
existing `local_thumbnail` protocol. One decoded sheet is cached in memory.
No original video seek or additional decoder is needed. Missing or invalid
grids degrade to the timestamp and chapter. A new handoff invalidates the old
preview generation, and the worker cannot serve a closed or revoked source.

For chapter rows, call `okp_jellyfin_chapter_frame(location, start, end,
pixels, capacity)` on a worker. It shares the active reader's Trickplay
grid and decoded sheet with hover. Times are seconds. The first sample
in the half-open interval [start, end) supplies the thumbnail. Zero end
means unknown. The seek target remains the original chapter time. Supply
at least 57,600 writable bytes for a 160×90 BGRx frame. A false result
leaves the buffer unchanged, including when no sample falls inside the
chapter. Request only current and visible rows. Discard late replies if
the panel closes, the session becomes private or the source changes.

For an open Direct Play location, `okp_jellyfin_focus(location, actor)` is
a blocking worker call. Pass -1 to read the title's cast and timed chapters,
or the zero-based index of an actor in that cast to include other visible
movies in the same library account. The caller owns the resulting JSON
(`title`, `cast`, `chapters`, `otherMovies`) and releases it with
`okp_string_free`. A null result means the information is unavailable.
The shell must discard late results after dismissal or a source change.
Only the current chapter is tied to the playback position. Cast credits
make no claim about the people visible in a particular frame. Opening
the overlay neither seeks nor changes the pause state. An optional
`okp_jellyfin_focus_portrait(location, actor)` call returns a base64 JPEG
for an actor in those credits or null for a missing portrait. Release it
with `okp_string_free`. A shell supplies no person ID or remote image URL.

## Watch history

The session keeps the watch history in `history.json` under `data_dir`, in the
same document the Linux build writes (`okp_core::history::History`), so the
file moves between the two. Writes go to a temporary file that is flushed and
renamed over the old one; a shell never touches the file. The session writes
progress asynchronously. `okp_session_free` waits for the last save. Explicit
edits such as `history.remove`, dismissal and category changes return after
their write succeeds or rolls back.

What the session does on its own:

- An `open` without `resume_from` starts at the remembered position when the
  core resume rule allows it: past the opening part (the first 5%, at most
  60 s of a sound file and 6 minutes of anything else), before the last 30 s
  (the last 5% for media under 10 minutes), and not finished. Once that
  media has loaded,
  a `resumed` event reports the position. A `resume_from` in the open wins.
- Progress is saved every 10 s while playing, and on pause, `close`, the next
  `open`, `okp_session_free` and the engine quitting. Playing to the end marks
  the entry finished, so it opens from the start next time. A video shorter
  than the save interval keeps its last observed sample on a clean EOF.
  EOF alone creates no row when there was no sample or recording was suppressed.
- `select_track`, `set_subtitle_delay`, `set_volume` and `set_speed` are
  remembered for the current media and written with the next save, or 10 s
  after the first unsaved one, so a dragged slider writes once. Reopening it
  sets the volume and speed with the open, and selects the tracks (only those
  the file has) and sets the subtitle delay once it has loaded; tracks named in
  the open win.
- A rewind more than two minutes behind the main resume point saves a
  separate `preview_from` until three minutes of playback have accumulated.
  A pause or a seek alone cannot promote a preview. EOF clears both points.
- Private Session starts off. While enabled it hides previous views from every
  history query, returns zero for the entry count, records no progress and
  applies no saved choices. Turning it off leaves the current media suppressed
  until explicitly reopened.
- A `history.json` that is there but cannot be read (damaged, written by a
  newer build, or unreadable when the session starts) is never written over.
  The first save renames it to `history.json.unreadable-<unix seconds>` and
  then writes a new file; if the rename fails, nothing is written and
  `save_failed` follows. The page reports `read_failed` and, once the file has
  been moved, its new path in `unreadable_copy`.

| Document | Shape |
|---|---|
| Command | `{"command":{"history":{"action":{...}}}}`: `set_private {enabled}`, `remove {source}` (the media is untouched; removing the media that plays stops recording it until it is opened again), `clear {}` (removes all persisted rows without touching media files and suppresses incidental saves for currently playing media until explicitly reopened), `set_retention {retention}` (`forever`, `days_7`, `days_30`, `days_90`, `days_365`; persists to `settings.json` and prunes older entries immediately and on launch), `commit_trashed {source}` (commits a confirmed native Trash of a local file: removes the persisted row, prunes the playlist, unloads matching active playback and rejects URLs) |
| Reply | `{"result":{"history":{"result":{...}}}}`: `done {}`, `unchanged {}` or `failed {message}` (the file could not be written; nothing changed, except `commit_trashed` still unloads/suppresses an already-trashed active source) |
| Query | `{"query":{"history":{"query":{...}}}}`: `welcome_shelf {limit, utc_offset_seconds}`, `page {search, utc_offset_seconds}`, `page_window {search, utc_offset_seconds, limit}` (`search` may be left out) or `privacy {}` |
| Query reply | `{"result":{"history":{"result":{...}}}}`: `welcome_shelf {private_session, entries}`, `page {private_session, read_failed, unreadable_copy, summary, end_cap, sections}` (a section is `{bucket, header, entries}`, newest first), or `privacy {private_session, retention, retention_options, cleared, entry_count}` |
| Event | `{"history":{"event":{...}}}`: `resumed {position}`, `changed {}` (query again), `private_session {enabled}`, `save_failed {message}` (once until a save succeeds) |

An entry carries `source`, `title`, `location` (the folder breadcrumb),
`position`, `duration`, `progress` (0 to 1), `state` (`finished`, `progress`,
`barely`), `state_label`, `when_label`, `updated_at_unix` and `resume_from`
(where opening it starts, `null` for the start). Days and `when` labels are
local to the `utc_offset_seconds` the shell passes: its current offset, applied
to every entry. `welcome_shelf` and `page` omit files unavailable at session
startup. `page_window` includes unavailable files and marks them with
`available: false` and a null resume position, once the disk has said so (see
`timeline`). It filters by search, takes the
global prefix in newest-first order (history key breaks ties) and then groups
the results. Increase the limit to extend a page. The `end_cap` is empty
until all matching rows are included.

### Unified Continue and History

`continue_watching {limit, utc_offset_seconds, remote}` returns a
`welcome_shelf` ordered by `updated_at_unix`, newest first across local
files, URLs (including YouTube) and Jellyfin. Finished videos and short
views keep their place even when an older movie or episode can resume.
The shelf skips hidden and unavailable entries and shows at most one
entry per series or verified set of copies before applying `limit`.

Each entry without a saved resume point carries `recent: true`, except
for a next-episode suggestion. A suggestion wins a tie with its predecessor.
Use each entry's `resume_from` for playback. Disabling resume clears that
field in the reply without changing the order or the saved positions.

`timeline {search, utc_offset_seconds, limit, category, remote}` returns a
`page` with local and remote entries in time order. `category` is optional
and can be `movie`, `series`, `youtube`, `clip`, `concert` or `other`. The `summary` shows
recognised search filters when present. Consecutive rows with the same
`group` form a disclosure. The prefixes `short:` and `series:` distinguish
quick openings from episodes. A `copies:` disclosure groups verified copies
under the newest matching event. Each view keeps its timestamp, device and
position. Source, device and date filters apply to the individual views.
A page can exceed its limit to keep the last verified card together.

Neither `timeline` nor `page_window` waits for a disk. A local file counts as available
until its disk says otherwise, and each query has the files of its rows looked at again
on background threads, one per volume. `changed` follows when an answer differs, once for
all that came within 300 ms. An
error of a disk is no answer: the row stays as it was.

With `missing: true` the timeline lists only local entries whose file is gone,
one row each. `missing {}` answers `missing {count}` with how many there are. Both
answer from the last check without touching the disk; `missing {}` has every local
file checked again on a background thread, and `changed` follows if an answer
differs, so the first count can be 0. An
unavailable entry whose drive is not connected carries `offline: true` and is never
counted as missing. In doubt a file is offline: also when its folder is empty but for
hidden files, as an unmounted volume leaves it.
`remove_missing {sources}` takes the entries the user confirmed, checks them again
for one second at most, and removes those still gone in one write; when the disk
does not answer it fails and removes nothing. It also fails when none is proven gone
and one is in doubt: its disk is not connected or gives an error, or its folder is empty.
`unchanged` means that there was nothing to remove: all of them are back, their entries
are gone already, or the session is private.
`relocate {source, to}` moves an entry, with its position and bookmarks, to the
local video or audio file `to`, which it looks at for one second at most; an entry `to` already has is merged, keeping the furthest
progress.

Both queries accept an optional `remote` array from the active authenticated
profile. Each snapshot contains `id`, `title`, `category`, `position`,
`duration`, `finished`, `updated_at_unix` and optionally `series_id`, `device`,
`preview_from`, `next_episode` and `equivalent_paths`. IDs are opaque SHA-256 digests bound to
the server and profile. Supply a device only when known. A next episode
inherits ranking time from its predecessor and never appears in the timeline.
Discard the array and all derived views on sign-out or profile change.
The session does not save this array.

`library_marks {paths}` returns `library_marks {private_session, marks}` for
the exact absolute local paths already enumerated by the folder scanner.
Each mark has `path`, `duration`, `progress`, `state`, `state_label`,
`resume_from` and `preview_from`. The session looks up the in-memory
document without checking media availability or decoding artwork. A private
session returns an empty array. Hidden, unknown, duplicate and URL keys
are omitted. The shell still checks the folder grant when opening a file.

Include an absolute local path in `equivalent_paths` only while the library
still holds a valid same-file proof for the current profile and edition.
Ambiguous paths and URLs are ignored. Continue selects the newest available
copy. Grouping confers no permission to write progress or transfer positions.

For a reply with `remote_id`, the `source.location` string is an identity
only. Reopen through the authenticated library using `remote_id`. Never send
this source to the player, replay cache, file controls or URL downloader.

`set_category {source, category}` corrects a local classification. Pass
`null` to restore automatic classification. `set_continue_hidden {source,
hidden}` and `set_history_hidden {source, hidden}` preserve the underlying
resume point. A successful new open restores visibility. For remote views,
use `set_remote_hidden {id, updated_at_unix, from_history, hidden}` with
the view's timestamp and opaque item ID. For a Continue dismissal of a series
use the series ID instead. These local choices expire on a later view and
never write to the server.

Clearing history removes local records, including bookmarks and resume
points. The Mac, Windows and Linux shells also clear local viewing marks for
the connected Jellyfin profile when viewing is enabled. A refresh can import server views
again. To avoid revealing previously hidden items, `clear` retains the
profile-scoped dismissal keys and timestamps. They carry no titles, paths,
devices or progress. A newer event becomes visible and the retention
policy prunes expired dismissals.

A local entry whose file has a ready karaoke result in the cache, for its
current size and modification time, carries `karaoke: true`; the flag is
omitted otherwise. It is never stored in the history file: a background thread
checks the cache, and a changed answer arrives as `history` `changed`. The
karaoke `open {source, resume_from}` command opens such a source and starts
karaoke from the cache once it loads. If the result has disappeared, the
original audio plays and the karaoke status reports the cache miss. The
`open` action never uploads. The regular karaoke `start` action is available
for an explicit retry.

History events are discrete: they keep their order among the `error` events.
The golden documents for this group are in
`rust/crates/okp-session/fixtures/history/`.

## Threading and ownership

- Folder listings and playlist-file reads run on short-lived scan threads of
  their own, never on a caller's thread or the event thread. A scan thread only
  hands its result to the event thread; one stuck on a hung mount is abandoned.
- The session runs its own event thread. The wakeup is called on that thread,
  once per batch: after it fires it fires again only when
  `okp_session_drain_events` has taken the batch. The wakeup should only
  schedule a drain on the shell's main thread. It may call
  `okp_session_drain_events`, `okp_session_dispatch` and `okp_session_query`,
  but never `okp_session_set_wakeup` or `okp_session_free`.
- If events are already waiting when a wakeup is installed, it fires promptly.
- When `okp_session_set_wakeup` returns, the replaced wakeup is not running
  and is never called again, so its `ctx` may be released. `ctx` must be usable
  from the event thread while it is installed.
- `okp_session_dispatch`, `okp_session_query` and `okp_session_drain_events`
  may be called from any thread.
- The render calls belong to the shell's render thread, with the OpenGL
  context they draw into current: `okp_session_render_create` once that
  context exists (a repeated call does nothing), `okp_session_render_update`,
  `okp_session_render` and `okp_session_render_report_swap` per frame, and
  `okp_session_render_destroy` before the context goes away and before
  `okp_session_free`. They may run while other threads dispatch, query and
  drain. `okp_session_render` returns false when there is no render context or
  libmpv failed to draw.
- Advanced control binds the render thread: it must never wait for a thread
  that is inside another `okp_session_*` call (libmpv may be waiting for the
  render thread at that moment), and it must call `okp_session_render_update`
  promptly after every `update` callback. The callback itself must not call
  any `okp_session_*` function.
- `update_ctx` must be usable from an engine thread until
  `okp_session_render_destroy` returns; after that the callback never runs
  again.
- `okp_session_free` discards undrained events, stops the event thread and
  shuts libmpv down. When it returns the wakeup is not running and never runs
  again. It must not race any other call on the same session.
- Every `char *` returned by the session is owned by the caller and released
  with `okp_string_free`. These functions never return null; a null session or
  a null or non-UTF-8 argument is answered with `rejected` / `invalid_argument`
  (or an empty batch).
- `okp_session_new` returns null on failure and copies a nul-terminated message
  into `error_buffer` when one is given.
- JSON never carries video frames.

### Movie details and the In Focus reference edit

Send `{"action":"details","id":"…"}` for a visible catalogue item. This reads
PlaybackInfo and credits without opening a video. The response contains
`details`, `multiple` and `versions`. Use the opaque `details.key` for cast
lookups and chapter images until the next page or visibility change. Portrait
indices start with the cast, followed by crew. Crew indices are for portraits
only. The key cannot start playback. Omit empty sections in the UI.

For an explicit choice send `play` with the item ID, version ID and
`selection` containing the returned `revision` and optional integer `audio`
and `subtitle` server stream indices. Omit an index for automatic selection.
Subtitle index -1 means off. A change to the source or track layout requires a
fresh choice. File-local options apply only to the one-shot stream. Multiple
sources suppress movie-level resume and chapter starts.

The first scene sheet targets the Blender Foundation's
[Tears of Steel, 720p](https://download.blender.org/demo/movies/ToS/tears_of_steel_720p.mov)
(SHA-256 `efa9062d9cdb7a338e40ad530dfdf234806743f29ae6a1a136b97ece4e588e8f`).
No media is bundled. The film credits at 10:03, 10:06 and 10:22 are the
sources for the score, cast and production fact. Set `OKP_SCENE_REFERENCE`
to this file for the optional integration check and the local-media-tools
verification run. Check 00:32, 10:03, 00:36 and 00:28 in that order.

For a local file, call `okp_local_scene_movie` on a worker. For Direct Play,
read `verifiedScenes` from the focus reply. Only when verified, call
`okp_reference_scene_at` with the current playback time in seconds and whether
the original audio is selected. Both return owned JSON or null, released with
`okp_string_free`. Null clears the scene. The identity check uses byte length
and SHA-256 of three 64 KiB samples, not an integrity check of the entire file.
There is no title fallback.

#### Who is on screen

`okp_jellyfin_people(location, seconds)` names the cast members on screen in
an open Jellyfin film. A build with the `faces` feature, which is the macOS
one, works this out itself. It compares the portraits of the cast with the
seek previews that Jellyfin has already made. The film is not opened for this,
no recognition service is asked and no picture leaves the computer. The answer
is kept as a small file in the cache folder.

The work begins with the first `{"action":"scout","library":…}` after a
content policy. The film that is open is always answered. With `library` true
the other films of the library are prepared ahead of time, one after another,
while no Jellyfin film is open. The macOS shell sends true only with plentiful
power and nothing playing. The recognizer is a 39 MB model. It is downloaded
once from GitHub, when the first film needs it, and accepted only with its
known SHA-256.

`okp_jellyfin_allow_scenes(client, false)` turns all of this off. It holds for
every sign-in of the client, does not wait for a request and may overlap one.
A download stops, and neither the library nor the open film is worked on.
Files that are there already stay. While it is off a shell does not show the
reply of `okp_jellyfin_people`, which can still say `preparing` or `offline`.
`true` lets the work go on, also for a film that is open. The library waits for
the next `scout` with `library` true, because the shell has not said meanwhile
that something plays. On macOS the switch
is «Show who is on screen» in Settings, Integration, Jellyfin. It is on unless
the viewer turns it off, and is kept per computer, not per account.

The switch does not cover the sheet of the reference film above. Its names are
part of the app: nothing is downloaded or compared for them, and they are shown
also while the switch is off.

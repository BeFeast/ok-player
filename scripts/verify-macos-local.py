#!/usr/bin/env python3
"""Exercise the relocated macOS preview and save a verdict even when AppKit fails."""
import argparse
from contextlib import contextmanager
from email import policy
from email.parser import BytesParser
from functools import lru_cache
import hashlib
import importlib.util
from http.server import BaseHTTPRequestHandler, SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from threading import Event, Lock, Thread
from urllib.parse import parse_qs, urlsplit
from uuid import UUID

ROOT = Path(__file__).resolve().parent.parent
SCENARIOS = ROOT / "macos" / "verification"
ARCHIVE = "ok-player-macos-arm64.zip"
BACKGROUND_LAUNCH = "background-launch"
PLAYBACK_CADENCE = "playback-cadence"
PLAYER_BUNDLE_ID = "uk.oklabs.ok-player"
WINDOW_CONTROLS = {
    "window-chrome": "title_misaligned",
    "window-fullscreen": "video_fullscreen_disabled",
    "window-fit": "initial_fit_disabled",
    "window-float": "floating_level_disabled",
}
TRANSPORT_CONTROLS = {
    "osc-layout": ("slot_collapse_disabled", {"osc_layout:narrow", "osc_layout:floor", "osc_layout:more"}),
    "osc-idle-and-pins": ("panel_pin_disabled", {"osc_idle_and_pins:panel"}),
    "osc-volume-speed": ("volume_wheel_disabled", {"osc_volume_speed:wheel"}),
    "osc-volume-reset": ("volume_unity_reset_disabled", {"osc_volume_reset:speaker_boosted",
                                                         "osc_volume_reset:speaker_muted",
                                                         "osc_volume_reset:slider"}),
    "osc-status": ("copy_details_disabled", {"osc_status:copy_details"}),
    "osc-seek-and-ab": ("ab_loop_disabled", {"osc_seek_and_ab:ab_loop"}),
}
# The player closes a clip at its end, and nothing is being played or saved from then on. A clip
# that ends before a wait does would shorten its limit: the waits of the replay cache, of up to
# 12 seconds, come one after another while it plays (#1538).
REPLAY_CLIP_SECONDS = {"integration-replay-cache": 60, "settings-integration": 6}
TRACK_CONTROLS = {
    "audio-switcher": "track_pin_disabled",
    "subtitle-switcher": "track_pin_disabled",
}
QUEUE_CONTROLS = {
    "queue-show": ("queue_pin_disabled", {"queue_show:pin"}),
    "queue-edit": ("queue_move_disabled", {"queue_edit:reorder"}),
    "queue-single": ("queue_add_disabled", {"queue_single:add"}),
    "queue-clear": ("queue_clear_disabled", {"queue_clear:cleared"}),
    "queue-modes-m3u": ("auto_advance_toggle_disabled", {"queue_modes_m3u:auto_advance_stop"}),
}
SETTINGS = "settings-shell-appearance"
PLAYBACK_SETTINGS = "settings-playback"
SUBTITLE_SETTINGS = "settings-subtitles"
ADVANCED_SETTINGS = "settings-advanced"
UPDATES = "updates-status"
UPDATES_ROUTE = "settings-updates-route"
ABOUT_CONTROLS = {
    "about-identity": ("about_copy_disabled", {"about-identity:copy_diagnostics"}),
    "about-geometry": ("about_owner_cleanup_disabled", {"about-geometry:owner_close"}),
    "about-first-activation": (
        "settings_screen_anchor_disabled",
        {"about-first-activation:settings_on_player_screen", "about-first-activation:about_on_player_screen"},
    ),
}
SETTINGS_PHASES = ("edit", "light-relaunch", "auto-relaunch")
PLAYBACK_SETTINGS_PHASES = ("edit", "relaunch")
SUBTITLE_SETTINGS_PHASES = ("edit", "relaunch")
ADVANCED_SETTINGS_PHASES = ("edit", "reset", "defaults")
SHORTCUT_SETTINGS = "settings-shortcuts"
SHORTCUT_SETTINGS_PHASES = ("edit", "relaunch")
LEGACY_SETTINGS = {
    "version": 1,
    "appearance": {"theme": " Dark ", "accent_source": "System"},
    "playback": {"volume": 67.0, "resume": False},
    "profile_extension": {"keep": True},
}
OPEN_CONTROLS = {
    "welcome-first-run": ("welcome_focus_disabled", {"welcome_first_run:focus"}),
    "open-files-folders": ("folder_picker_files_enabled", {"open_files_folders:folder-filter"}),
    "open-drag-drop": ("welcome_drop_highlight_disabled", {"open_drag_drop:welcome-accent"}),
    "open-direct-url": ("open_url_invalid_replaces_playback", {"open_direct_url:invalid_preserves_playback"}),
    "open-youtube": ("youtube_missing_tooling_unhandled", {"open_youtube:missing_tooling_inline"}),
}
HISTORY_CONTROLS = {
    "welcome-resume-shelf": ("history_poster_disabled", {"welcome_resume_shelf:poster"}),
    "history-page": ("history_pagination_disabled", {"history_page:pagination"}),
    "welcome-private-and-drop": ("private_session_toggle_disabled", {"welcome_private_and_drop:private_guard"}),
    "history-privacy-retention": ("history_retention_persistence_disabled", {"history_privacy_retention:relaunch_retention"}),
    "history-remove-trash-clear": ("history_trash_failure_removes_row", {"history_remove_trash_clear:trash_failure_preserves_state"}),
}
HISTORY_RETENTION = "history-privacy-retention"
HISTORY_RETENTION_PHASES = ("configure", "relaunch")
CHAPTERS_CONTROLS = {
    "chapters-panel": ("chapter_arrows_disabled", {"chapters_panel:osc_chapter_arrows"}),
    "chapters-interval-markers": ("interval_markers_disabled", {"interval_markers:rows", "interval_markers:ticks"}),
    "chapter-thumbnails": ("seek_preview_stale_guard_disabled", {"chapter_thumbnails:stale_source_guard"}),
    "bookmarks": ("bookmark_private_guard_disabled", {"bookmarks:private_guard"}),
}
BOOKMARKS = "bookmarks"
BOOKMARKS_PHASES = ("edit", "relaunch")
ACTION_CONTROLS = {
    **TRANSPORT_CONTROLS,
    **OPEN_CONTROLS,
    **ABOUT_CONTROLS,
    **QUEUE_CONTROLS,
    **HISTORY_CONTROLS,
    **CHAPTERS_CONTROLS,
    "window-drag": ("window_drag_disabled", {"window_drag:video_moves_window", "window_drag:background_moves_window"}),
    "window-chrome": ("title_misaligned", {f"window_chrome:alignment:{checkpoint}"
                                         for checkpoint in ("welcome", "playing", "revealed")}),
    "welcome-return": ("inactive_video_visible", {f"welcome_return:canvas:{checkpoint}" for checkpoint in
                       ("after-eof", "after-close-menu", "after-close-shortcut", "after-open-another")}),
    "context-idle-and-playback": ("context_clamp_disabled", {"context:work_area_clamp"}),
    "command-keyboard": ("text_priority_disabled", {"keyboard:text_priority"}),
    "command-companion-space": ("companion_space_disabled", {f"companion_space:{window}" for window in
                                                             ("settings", "about", "history", "media_information")}),
    "compact-mini": ("compact_snap_disabled", {"compact_mini:corner_snap"}),
    "compact-mini-floor": ("compact_clearance_disabled", {"compact_mini_floor:clearance"}),
    "compact-music": ("music_auto_entry_disabled", {"compact_music:auto_entry"}),
    "lyrics-sidecar": ("lyrics_active_highlight_disabled", {"lyrics_sidecar:active_highlight"}),
    "lyrics-lookup": ("lyrics_lookup_cancel_disabled", {"lyrics_lookup:cancel_in_flight"}),
    "karaoke-stems": ("karaoke_cancel_disabled", {"karaoke_stems:cancel_in_flight"}),
    "karaoke-vocal-blend": ("karaoke_blend_disabled", {"karaoke_blend:level_applied"}),
    "karaoke-service-settings": ("karaoke_service_test_disabled", {"karaoke_service:test_reports_states"}),
    "remote-control-settings": ("remote_control_switch_disabled", {"remote_control:switch_starts_server"}),
    "karaoke-live-progress": ("karaoke_live_ws_refused", {"karaoke_live:progress_over_ws"}),
    "karaoke-history": ("karaoke_history_badge_hidden", {"karaoke_history:badge_shown"}),
    "ok-player-links": ("ok_player_link_validation_disabled", {"ok_player_links:reject_unsafe"}),
    "system-media-controls": ("system_media_controls_disabled", {"system_media_controls:now_playing_and_remote"}),
    "system-repeat-shuffle": ("remote_playlist_modes_disabled", {
        "system_repeat_shuffle:repeat_all", "system_repeat_shuffle:repeat_one",
        "system_repeat_shuffle:shuffle_true"}),
    "integration-browser-and-companion": (
        "integration_status_misreported",
        {"integration_browser_and_companion:truthful_file_associations"},
    ),
    "settings-integration": (
        "replay_cache_limit_persistence_disabled",
        {"settings_integration:limit_persistence"},
    ),
    "integration-replay-cache": (
        "replay_cache_cleared_before_reopen",
        {"integration_replay_cache:plain_reopen_plays_copy"},
    ),
    "capture-clean-and-subtitled": (
        "screenshot_subtitles_omitted",
        {"capture_clean_and_subtitled:subtitled_differs_from_clean"},
    ),
    "capture-export-clip": (
        "clip_export_stream_blocked",
        {"capture_export_clip:online_stream"},
    ),
    "save-online-video": (
        "save_video_prepared_exposed_as_completed",
        {"save_online_video:prepared_not_completed"},
    ),
    PLAYBACK_SETTINGS: ("playback_persistence_disabled", {"settings_playback:relaunch_persistence"}),
    "subtitle-extended": (
        "subtitle_secondary_guard_and_clearance_disabled",
        {"subtitle_extended:secondary_isolation", "subtitle_extended:title_clearance"},
    ),
    SUBTITLE_SETTINGS: ("subtitle_style_apply_disabled", {"settings_subtitles:rendered_style_pixels"}),
    "settings-audio": ("audio_normalization_command_ignored", {"settings_audio:observed_normalization"}),
    "settings-video": ("video_rotation_disabled", {"settings_video:rendered_rotation"}),
    ADVANCED_SETTINGS: (
        "mpv_config_live_apply_and_presentation_disabled",
        {"settings_advanced:live_deband", "settings_advanced:rejected_status", "settings_advanced:editor_surface"},
    ),
    "media-information": ("media_information_source_refresh_disabled", {"media_information:source_refresh"}),
    UPDATES_ROUTE: ("updates_search_route_disabled", {"settings_updates_route:search_route"}),
    SHORTCUT_SETTINGS: ("shortcut_menu_refresh_disabled", {"settings_shortcuts:live_menu_equivalent"}),
}
CONTROLS = {
    **TRACK_CONTROLS,
    "subtitle-lift": "subtitle_clearance_disabled",
    SETTINGS: "appearance_persistence_disabled",
    UPDATES: "bad_manifest_signature",
    **WINDOW_CONTROLS,
    **{scenario: entry[0] for scenario, entry in ACTION_CONTROLS.items()},
}
OPEN_FIXTURE = "open-preview.mp4"
HISTORY_FIXTURE = "history-preview.mkv"
FIXTURE_SUBTITLES = {
    "subtitle-lift.mp4": (".srt",),
    "capture-subtitled.mp4": (".srt",),
    "A Serious Man (2009) {tmdb-12573}.mp4": (".en.hi.srt", ".he.srt", ".ru.hi.srt"),
}
# Keep both lines active across the exact seeks and the real OSC timeout.
SIDECAR = """1
00:00:02,000 --> 00:00:17,500
FIRST SUBTITLE LINE
SECOND SUBTITLE LINE

"""


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


def tree_digest(root):
    """One digest over every path, link target and file byte under ROOT."""
    sha = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        sha.update(str(path.relative_to(root)).encode() + b"\0")
        if path.is_symlink():
            sha.update(b"link:" + os.readlink(path).encode())
        elif path.is_file():
            sha.update(digest(path).encode())
        sha.update(b"\0")
    return sha.hexdigest()


# Update controls that end without an install: the installed app must stay byte for byte.
UPDATE_KEEPS_INSTALLED = ("crash-before-restart", "withdrawn")
# An ordinary quit with the update staged installs it and opens nothing.
UPDATE_AT_QUIT = "quit-before-restart"


def command(*args, **kwargs):
    return subprocess.run(args, check=True, timeout=kwargs.pop("timeout", 30), **kwargs)


@lru_cache(maxsize=1)
def unified_driver():
    spec = importlib.util.spec_from_file_location("unified", ROOT / "scripts/verify-macos-unified.py")
    driver = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(driver)
    return driver


def is_unified(name):
    return (name.startswith("unified-") or name == "jellyfin-history") and name in unified_driver().HOSTED


def read_scenario(path):
    spec = json.loads(path.read_text())
    if path.stem == BACKGROUND_LAUNCH:
        if (spec["schema_version"] != 1 or spec["id"] != path.stem
                or spec["driver"] != "launch-services" or spec["observe_seconds"] != 60):
            raise ValueError("Invalid Launch Services scenario")
        return spec
    if path.stem == PLAYBACK_CADENCE:
        if (spec["schema_version"] != 1 or spec["id"] != path.stem or spec["driver"] != "cadence"
                or spec["window_seconds"] < 15 or not spec["passes"]):
            raise ValueError("Invalid playback cadence scenario")
        return spec
    actions = {"open", "pause", "seek", "capture", "play_to", "play_until_hidden", "pointer_reveal",
               "enter_fullscreen", "leave_fullscreen", "check_subtitle_menu",
               "size_window", "close_media", "double_click",
               "wait_for_eof", "close_media_shortcut", "open_another", "wait_for_chrome_hide", "advance_playlist",
               "small_work_area", "open_portrait", "resize_edges", "pin", "unpin", "overlap_window",
               "size_osc", "check_more", "check_seek", "check_idle", "check_pins", "show_volume",
               "check_wheel", "check_speed_mute", "set_unity", "open_stall", "release_stall", "open_failure",
               "check_failure_actions", "check_stale", "open_buffer", "release_buffer",
               "check_audio_switcher", "check_subtitle_switcher", "check_track_pin",
               "tab_welcome", "cancel_welcome_open", "picker_files", "picker_folder", "picker_playlist",
               "finder_open", "cancel_playback_open", "bad_drop", "drag_enter", "drag_exit",
               "drop_mixed", "drop_subtitle",
               "check_context_idle", "check_context_search", "check_context_empty",
               "check_context_pages", "check_context_corners",
               "check_playback_keys", "check_queue_keys", "check_escape_priority", "check_text_priority",
               "open_queue", "open_queue_url", "show_queue", "check_queue_jump", "preview_queue_move",
               "check_queue_edit", "open_queue_menu", "check_queue_actions", "check_queue_add",
               "open_queue_modes", "check_queue_repeat_one", "check_queue_shuffle_all",
               "check_queue_shuffle_eof_and_m3u",
               "enter_mini", "drag_mini", "resize_mini", "restore_mini", "wheel_mini", "seek_mini",
               "idle_mini", "accessible_mini", "feedback_open", "feedback_send",
               "history_play", "history_arrow", "history_search", "history_clear",
               "history_back", "history_resume", "history_more", "history_compact",
               "welcome_private_prepare", "welcome_private_drag_enter", "welcome_private_drop_play",
               "history_privacy_session", "history_privacy_record_and_retain", "history_privacy_arm_relaunch",
               "history_privacy_relaunch", "history_remove_and_trash_sheet", "history_trash_cancel_confirm_fail",
               "history_clear_sheet", "history_clear_cancel_and_confirm",
               "music_pause", "music_idle", "music_seek", "music_queue",
               "music_next", "music_round_trip", "open_music_video", "music_video_round_trip",
               "lyrics_advance", "lyrics_seek_back", "lyrics_click_row",
               "lyrics_switch_plain", "lyrics_switch_malformed", "lyrics_switch_missing",
               "lyrics_lookup_loading", "lyrics_lookup_cancel_switch", "lyrics_lookup_synced",
               "lyrics_lookup_fuzzy_plain", "lyrics_lookup_instrumental", "lyrics_lookup_unavailable",
               "lyrics_lookup_timeout", "lyrics_lookup_cache_sidecar",
               "karaoke_unreachable", "karaoke_start_progress", "karaoke_cancel", "karaoke_ready",
               "karaoke_toggle_original", "karaoke_failed", "karaoke_cached_reopen",
               "karaoke_blend_ready", "karaoke_blend_levels", "karaoke_blend_original", "karaoke_blend_no_vocals",
               "karaoke_service_open", "karaoke_service_blank", "karaoke_service_bad_url",
               "karaoke_service_unreachable", "karaoke_service_unauthorized", "karaoke_service_connected",
               "karaoke_service_remove_token",
               "remote_control_open", "remote_control_enable", "remote_control_pair", "remote_control_remove",
               "karaoke_live_progress", "karaoke_live_cancel", "karaoke_live_ready", "karaoke_live_drop",
               "karaoke_history_ready", "karaoke_history_badge", "karaoke_history_open", "karaoke_history_stale",
               "karaoke_history_cache_miss",
               "open_url_open_sheet", "open_url_submit_direct", "open_url_invalid_preserves",
               "open_url_paste_and_drop", "open_url_error", "open_url_retry_recover",
               "youtube_missing_tooling", "youtube_resolve_and_play", "youtube_dash_and_live",
               "youtube_private_and_stale", "youtube_outdated_error",
               "integration_link_open", "integration_link_queue", "integration_link_reject",
               "integration_link_disable", "integration_media_playing", "integration_media_remote_control",
               "integration_companion_launch", "integration_browser_bridge",
               "integration_settings_page", "integration_toggle_scheme_ui",
               "chapters_open_populated", "chapters_jump_and_arrows", "chapters_folder_page_keys",
               "bookmarks_add_rename_and_jump", "bookmarks_reopen_private_delete_and_unwritable",
               "settings_integration_prepare", "settings_integration_inspect_and_toggle",
               "replay_cache_capture_and_hit", "replay_cache_evict_miss_privacy_clear",
               "seek_thumb_open_and_hover_rapid", "seek_thumb_switch_to_stream",
               "seek_ab_readout_scrub_and_step", "seek_ab_set_loop_and_capture",
               "seek_ab_verify_loop_clear_and_live",
               "screenshot_clean_and_subtitled", "screenshot_clipboard_copy",
               "screenshot_settings_and_errors",
               "clip_export_open_eligible", "clip_export_run_and_verify",
               "clip_export_cancel_and_fail", "clip_export_online_stream",
               "subtitle_extended_no_subs", "subtitle_extended_dual_and_nav",
               "subtitle_extended_search_and_unsupported",
               "save_video_prepare_and_progress", "save_video_cancel_fail_and_complete",
               "save_video_private_and_local",
               "audio_settings_edit", "audio_settings_reopen",
               "media_information_open", "media_information_tab", "media_information_resize",
               "media_information_copy", "media_information_switch",
               "check_unity_reset", "check_companion_space", "check_queue_clear", "integration_media_modes", "chapters_interval_markers"}
    if path.stem == SETTINGS:
        actions.update({"settings_shortcut", "settings_context", "settings_legacy", "settings_search",
                        "settings_resize", "settings_system", "settings_light", "settings_auto",
                        "settings_player_input"})
    if path.stem == PLAYBACK_SETTINGS:
        actions.update({"settings_shortcut", "playback_open_page", "playback_check_initial_resume",
                        "playback_edit_controls", "playback_verify_relaunch"})
    if path.stem == SUBTITLE_SETTINGS:
        actions.update({"settings_shortcut", "subtitle_settings_open_and_live_style",
                        "subtitle_settings_autoload_and_scope", "subtitle_settings_verify_relaunch"})
    if path.stem == "settings-video":
        actions.update({"settings_shortcut", "video_settings_picture", "video_settings_geometry",
                        "video_settings_file_scope"})
    if path.stem == ADVANCED_SETTINGS:
        actions.update({"settings_shortcut", "advanced_edit", "advanced_reject", "advanced_reset", "advanced_defaults"})
    if path.stem == SHORTCUT_SETTINGS:
        actions.update({"settings_shortcut", "shortcuts_edit", "shortcuts_route", "shortcuts_reset"})
    if path.stem == UPDATES:
        actions.add("check_update")
    if path.stem == UPDATES_ROUTE:
        actions.update({"updates_route", "updates_start_check", "updates_finish_check", "updates_offer",
                        "updates_skip", "updates_offline", "updates_about"})
    if path.stem in ABOUT_CONTROLS:
        actions.update({"about_playback", "about_menu", "about_rail", "about_copy",
                        "about_resize", "about_footer", "about_close",
                        "about_first_settings", "about_first_menu"})
    if path.stem == "window-drag":
        actions.update({"drag_background", "drag_video", "drag_scrubber"})
    if (spec["schema_version"] != 1 or spec["id"] != path.stem
            or spec["appearances"] != ["light", "dark"] or not spec["steps"]):
        raise ValueError("Unsupported scenario ID, schema or appearances")
    for step in spec["steps"]:
        if spec["id"] == SETTINGS and step.get("phase") not in SETTINGS_PHASES:
            raise ValueError("Settings steps require a relaunch phase")
        if spec["id"] == HISTORY_RETENTION and step.get("phase") not in HISTORY_RETENTION_PHASES:
            raise ValueError("History retention steps require a relaunch phase")
        if spec["id"] == PLAYBACK_SETTINGS and step.get("phase") not in PLAYBACK_SETTINGS_PHASES:
            raise ValueError("Playback Settings steps require a relaunch phase")
        if spec["id"] == SUBTITLE_SETTINGS and step.get("phase") not in SUBTITLE_SETTINGS_PHASES:
            raise ValueError("Subtitle Settings steps require a relaunch phase")
        if spec["id"] == ADVANCED_SETTINGS and step.get("phase") not in ADVANCED_SETTINGS_PHASES:
            raise ValueError("Advanced Settings steps require a relaunch phase")
        if spec["id"] == SHORTCUT_SETTINGS and step.get("phase") not in SHORTCUT_SETTINGS_PHASES:
            raise ValueError("Shortcut Settings steps require a relaunch phase")
        if spec["id"] == BOOKMARKS and step.get("phase") not in BOOKMARKS_PHASES:
            raise ValueError("Bookmarks steps require a relaunch phase")
        if step["action"] not in actions:
            raise ValueError(f"Unsupported action {step['action']!r}")
        if step["action"] in {"seek", "seek_mini", "music_seek", "lyrics_advance", "lyrics_seek_back", "play_to"} and not isinstance(step.get("seconds"), (float, int)):
            raise ValueError("Seek and playback targets require numeric seconds")
        if step["action"] == "size_osc" and not isinstance(step.get("width"), (float, int)):
            raise ValueError("OSC resize requires a numeric width")
        if step["action"] == "capture":
            if (step.get("expect") not in {"no_cue", "clearance", "base_margin", "welcome", "playing", "chrome_hidden",
                                           "fullscreen", "restored", "landscape", "portrait", "idle",
                                           "floating", "normal", "repinned", "osc_row", "osc_hidden", "osc_pinned",
                                           "volume", "speed", "loading", "buffering", "failure", "recovered",
                                           "context_welcome", "context_video", "context_results", "context_empty",
                                           "keyboard_playback", "settings_light", "settings_auto", "settings_playback",
                                           "settings_audio", "updates_checking", "updates_current",
                                           "updates_available", "updates_offline", "media_information_streams",
                                           "media_information_stats",
                                           "track_panel", "chapters_panel", "seek_details", "clip_export",
                                           "open_evidence", "open_url_evidence", "about_identity", "about_footer", "queue_panel", "mini_hover",
                                           "mini_floor", "mini_hidden", "mini_accessible", "feedback_attached",
                                           "history_evidence", "music_artwork",
                                           "music_hidden", "music_queue", "music_placeholder", "music_video",
                                           "lyrics_synced", "lyrics_plain", "lyrics_missing",
                                           "lyrics_loading", "lyrics_instrumental", "lyrics_not_found",
                                           "karaoke_progress", "karaoke_ready", "karaoke_failed",
                                           "karaoke_service", "karaoke_blend", "karaoke_history", "remote_control",
                                           "integration_evidence", "integration_settings",
                                           "screenshot_evidence", "screenshot_settings",
                                           "subtitle_extended", "subtitle_search",
                                           "subtitle_title_clear", "subtitle_title_hidden",
                                           "settings_subtitles", "subtitle_styled_frame",
                                           "save_video_progress", "save_video_completed", "video_settings",
                                           "video_rotated_frame", "video_fitted_frame", "settings_advanced",
                                           "settings_shortcuts"}
                    or not step.get("name", "").replace("-", "").isalnum()):
                raise ValueError("Invalid capture checkpoint")
        if step["action"] == "check_subtitle_menu":
            labels = step["subtitle_labels"]
            if (not isinstance(labels, list) or not all(isinstance(label, str) for label in labels)
                    or step["selected_subtitle"] not in labels):
                raise ValueError("Subtitle menu check needs labels and an expected selected item")
    if is_unified(path.stem):
        if spec["fixture"] != unified_driver().fixture_name(path.stem) or spec["steps"] != [{"action": "open"}]:
            raise ValueError("Invalid unified scenario fixture or steps")
        return spec
    if spec["fixture"] not in {*FIXTURE_SUBTITLES, "01-h264-1080p24-tone.mp4", "landscape-4k.mp4",
                               "04-mkv-2audio-2subs.mkv", "mini-landscape.mp4", "welcome-return.mp4",
                               "music-with-art.mp3", "lyrics-synced.mp3", "lyrics-lookup-slow.mp3",
                               "karaoke-song.mp3", "karaoke-song.flac",
                               "modes-a.mp4", "playback-eligible.mp4", "replay-cache.mp4",
                               "01-chaptered.mkv", "bookmarks-clip.mkv", "interval-markers.mp4",
                               "chapter-thumbnails.mkv", "seek-ab.mkv", "clip-export.mkv", "save-video-fixture.mp4",
                               "subtitle-extended.mkv", "settings-subtitles.mkv",
                               "audio-settings.mkv", "video-settings.mp4", "media-information.mkv",
                               OPEN_FIXTURE, "S01E01.mp4", HISTORY_FIXTURE}:
        raise ValueError("Unknown scenario fixture")
    return spec


def fixture(ffmpeg, temporary, spec, receipt):
    video = temporary / spec["fixture"]
    version = command(ffmpeg, "-version", capture_output=True, text=True).stdout.splitlines()[0]
    receipt["fixture"] = {"ffmpeg_version": version, "ffmpeg_sha256": digest(Path(ffmpeg))}
    if is_unified(spec["id"]):
        # No adjacent media for Finder to enqueue and no user-provided sidecars.
        media = temporary.resolve() / "media"
        media.mkdir(mode=0o700)
        video = media / video.name
        seconds = unified_driver().generate_movie(command, ffmpeg, video)
        receipt["fixture"].update(seconds=seconds, **{video.name: digest(video)})
    elif spec["id"] == BACKGROUND_LAUNCH:
        short_clip = video.with_name("landscape-hevc.mov")
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=size=3840x2160:rate=3", "-t", "4",
                "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p10le",
                "-x265-params", "pools=2:frame-threads=2:log-level=error",
                "-color_primaries", "bt2020", "-color_trc", "arib-std-b67",
                "-colorspace", "bt2020nc", "-tag:v", "hvc1", short_clip, timeout=90)
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error", "-stream_loop", "-1",
                "-display_rotation", "-90", "-i", short_clip, "-t", "75", "-c", "copy", video)
        receipt["fixture"].update(video_codec="hevc", pixel_format="yuv420p10le",
                                  dimensions=[3840, 2160], rotation=-90)
    elif spec["id"] == PLAYBACK_CADENCE:
        # Two seconds of 59.94 fps HEVC Main 10, looped without re-encoding: the
        # acceptance clip's codec, depth and rate at a size a hosted runner's
        # virtual GPU can present.
        short_clip = video.with_name("cadence-short.mov")
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", f"testsrc2=size={spec['fixture_size']}:rate=60000/1001", "-frames:v", "120",
                "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p10le",
                "-x265-params", "pools=2:frame-threads=2:log-level=error",
                "-tag:v", "hvc1", short_clip, timeout=120)
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error", "-stream_loop", "19",
                "-i", short_clip, "-c", "copy", video, timeout=60)
        receipt["fixture"].update(video_codec="hevc", pixel_format="yuv420p10le",
                                  dimensions=[int(n) for n in spec["fixture_size"].split("x")],
                                  frame_rate="60000/1001", seconds=40)
    elif spec["id"] == "compact-music":
        music_fixtures(ffmpeg, video, receipt["fixture"])
    elif spec["id"] == "lyrics-sidecar":
        lyrics_fixtures(ffmpeg, video, receipt["fixture"])
    elif spec["id"] == "lyrics-lookup":
        lyrics_lookup_fixtures(ffmpeg, video, receipt["fixture"])
    elif spec["id"] in {"karaoke-stems", "karaoke-service-settings", "karaoke-vocal-blend",
                                      "karaoke-live-progress", "karaoke-history"}:
        karaoke_fixtures(ffmpeg, video, receipt["fixture"])
    elif video.name in {"01-chaptered.mkv", "bookmarks-clip.mkv"}:
        video = chapters_fixtures(ffmpeg, temporary, spec["id"], receipt["fixture"])
    elif video.name in {"chapter-thumbnails.mkv", "seek-ab.mkv"}:
        video = seek_details_fixtures(ffmpeg, temporary, spec["id"], receipt["fixture"])
    elif video.name == "clip-export.mkv":
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=18",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=18",
                "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast",
                "-pix_fmt", "yuv420p", "-g", "24", "-c:a", "aac", "-b:a", "96k", "-ac", "1",
                "-threads", "1", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                str(video))
        stream = temporary / "stream.mp4"
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-i", str(video), "-c", "copy", "-movflags", "+faststart", str(stream))
        receipt["fixture"][video.name] = digest(video)
        receipt["fixture"][stream.name] = digest(stream)
    elif video.name == "S01E01.mp4":
        video = queue_fixtures(ffmpeg, temporary, spec["id"], receipt["fixture"])
    elif video.name == "modes-a.mp4":
        video = queue_modes_fixtures(ffmpeg, temporary, receipt["fixture"])
    elif video.name == "playback-eligible.mp4":
        video = playback_settings_fixtures(ffmpeg, temporary, receipt["fixture"])
    elif video.name == "subtitle-extended.mkv":
        video = subtitle_extended_fixtures(ffmpeg, temporary, receipt["fixture"])
    elif video.name == "video-settings.mp4":
        video_settings_fixtures(ffmpeg, video, receipt["fixture"])
    elif video.name == "settings-subtitles.mkv":
        video = subtitle_settings_fixtures(ffmpeg, temporary, receipt["fixture"])
    elif video.name == "audio-settings.mkv":
        audio_settings_fixtures(ffmpeg, video, receipt["fixture"])
    elif video.name == "media-information.mkv":
        media_information_fixtures(ffmpeg, video, receipt["fixture"])
    elif video.name == "interval-markers.mp4":
        # 95 s without chapter metadata: interval markers every 30 s (0, 30, 60, 90).
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "smptebars=s=640x360:r=12:d=95",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "12",
                "-threads", "1", "-map_metadata", "-1", "-map_chapters", "-1", "-fflags", "+bitexact",
                "-flags", "+bitexact", "-movflags", "+faststart", str(video), timeout=120)
        receipt["fixture"][video.name] = digest(video)
    elif video.name == "replay-cache.mp4":
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", f"color=c=0x1e3a5f:s=320x180:r=12:d={REPLAY_CLIP_SECONDS[spec['id']]}",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                "-threads", "1", "-map_metadata", "-1", "-fflags", "+bitexact",
                "-flags", "+bitexact", "-movflags", "+faststart", str(video))
        receipt["fixture"][video.name] = digest(video)
    elif video.name == "save-video-fixture.mp4":
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=18",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=18",
                "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast",
                "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-ac", "1", "-threads", "1",
                "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                "-movflags", "+faststart", str(video))
        mkv = temporary / "save-video-fixture.mkv"
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-i", str(video), "-c", "copy", "-map_metadata", "-1",
                "-fflags", "+bitexact", "-flags", "+bitexact", str(mkv))
        receipt["fixture"][video.name] = digest(video)
        receipt["fixture"][mkv.name] = digest(mkv)
    elif video.name == "04-mkv-2audio-2subs.mkv":
        track_fixtures(ffmpeg, video, receipt["fixture"])
    elif video.name == "welcome-return.mp4":
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "color=c=magenta:s=640x288:r=24:d=4", "-c:v", "libx264",
                "-pix_fmt", "yuv420p", "-threads", "1", "-movflags", "+faststart", str(video))
        broken = temporary / "broken" / "invalid.mp4"
        broken.parent.mkdir()
        broken.write_text("Invalid media fixture\n", encoding="utf-8")
        next_clip = temporary / "next" / "second.mp4"
        next_clip.parent.mkdir()
        os.link(video, next_clip)
        receipt["fixture"].update({video.name: digest(video), "broken/invalid.mp4": digest(broken),
                                   "next/second.mp4": digest(next_clip)})
    elif video.name == HISTORY_FIXTURE:
        sources = [(video, "testsrc2=s=640x360:r=24:d=18"),
                   (temporary / "history-dark.mkv", "color=c=black:s=640x360:r=24:d=18")]
        for path, source in sources:
            command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                    "-f", "lavfi", "-i", source,
                    "-c:v", "libx264", "-preset", "ultrafast", "-threads", "1", "-pix_fmt", "yuv420p",
                    "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact", str(path))
            receipt["fixture"][path.name] = digest(path)
    elif video.name == OPEN_FIXTURE:
        if spec["id"] in {"open-direct-url", "open-youtube"}:
            command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                    "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=18",
                    "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=18",
                    "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast",
                    "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-ac", "1", "-threads", "1",
                    "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                    "-movflags", "+faststart", str(video))
            receipt["fixture"][video.name] = digest(video)
            if spec["id"] == "open-youtube":
                video_only = temporary / "open-preview-video.mp4"
                audio_only = temporary / "open-preview-audio.m4a"
                command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                        "-i", str(video), "-map", "0:v", "-c:v", "copy", "-movflags", "+faststart", str(video_only))
                command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                        "-i", str(video), "-map", "0:a", "-c:a", "copy", "-movflags", "+faststart", str(audio_only))
                receipt["fixture"][video_only.name] = digest(video_only)
                receipt["fixture"][audio_only.name] = digest(audio_only)
        else:
            command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                    "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=18", "-c:v", "libx264",
                    "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
                    "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                    "-movflags", "+faststart", str(video))
            receipt["fixture"][video.name] = digest(video)
        if spec["id"] not in {"welcome-first-run", "open-direct-url", "open-youtube"}:
            folder = temporary / "Episodes"
            folder.mkdir()
            for clip in [temporary / "second.mp4", folder / "Episode 10.mp4", folder / "Episode 2.mp4"]:
                os.link(video, clip)
                receipt["fixture"][str(clip.relative_to(temporary))] = digest(clip)
            for name, contents in {"ordered.m3u": "#EXTM3U\nsecond.mp4\nopen-preview.mp4\n",
                                   "external.he.srt": SIDECAR, "notes.txt": "Unsupported fixture\n"}.items():
                path = temporary / name
                path.write_text(contents, encoding="utf-8")
                receipt["fixture"][name] = digest(path)
    elif video.name == "mini-landscape.mp4":
        for path, size in [(video, "640x360"), (temporary / "portrait.mp4", "360x640")]:
            command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                    "-f", "lavfi", "-i", f"color=c=0xeceef0:s={size}:r=24:d=30",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", "-threads", "1",
                    "-g", "12", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                    "-movflags", "+faststart", str(path))
            receipt["fixture"][path.name] = digest(path)
    elif video.name in FIXTURE_SUBTITLES:
        for suffix in FIXTURE_SUBTITLES[video.name]:
            subtitle = video.with_suffix(suffix)
            subtitle.write_text(SIDECAR, encoding="utf-8")
            receipt["fixture"][subtitle.name] = digest(subtitle)
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "color=c=0x303030:s=640x360:r=24:d=18",
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-threads", "1",
                "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
                "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                "-movflags", "+faststart", str(video))
        receipt["fixture"][video.name] = digest(video)
    else:
        fixtures = [(video, "1920x1080")]
        if spec["id"] == "window-fit":
            fixtures = [(video, "3840x2160"), (temporary / "portrait.mp4", "1080x1440")]
        for path, size in fixtures:
            if spec["id"] == "window-fit":
                sources = ["-f", "lavfi", "-i", f"smptebars=s={size}:r=24:d=12"]
            else:
                # Match the reference's pattern without testsrc2's burned-in timecode.
                sources = [
                    "-f", "lavfi", "-i", f"testsrc2=s={size}:r=24:d=60",
                    "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=60",
                    "-vf", "drawbox=x=0:y=0:w=125:h=55:color=red:t=fill", "-c:a", "aac",
                ]
            command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error", *sources,
                    "-c:v", "libx264", "-preset", "ultrafast", "-threads", "2", "-pix_fmt", "yuv420p",
                    "-g", "48", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                    "-movflags", "+faststart", str(path), timeout=120)
            receipt["fixture"][path.name] = digest(path)
    return video


def music_fixtures(ffmpeg, audio, provenance):
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    extras = audio.parent / "extras"
    extras.mkdir()
    plain = extras / "music-no-art.mp3"
    video = extras / "music-video.mp4"
    cover = audio.parent / "assets" / "cover.jpg"
    cover.parent.mkdir()
    original = os.environ.get("OKP_VERIFY_MUSIC_TONE")
    if original:
        command(*prefix, "-i", original, "-map", "0:a:0", "-map_metadata", "-1", "-c:a", "copy", str(plain))
    else:
        command(*prefix, "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=30",
                "-c:a", "libmp3lame", "-b:a", "64k", "-fflags", "+bitexact", str(plain))

    command(*prefix, "-f", "lavfi", "-i", "color=c=0x163065:s=512x512:r=1",
            "-vf", "drawbox=x=42:y=42:w=428:h=428:c=0x2563eb:t=16,"
                   "drawbox=x=96:y=96:w=224:h=224:c=0x38bdf8:t=fill,"
                   "drawbox=x=192:y=192:w=224:h=224:c=0x2563eb:t=fill",
            "-frames:v", "1", "-threads", "1", str(cover))
    command(*prefix, "-i", str(plain), "-i", str(cover), "-map", "0:a", "-map", "1:v",
            "-c", "copy", "-id3v2_version", "3", "-disposition:v:0", "attached_pic",
            "-metadata", "title=Blue Hour", "-metadata", "artist=OK Player",
            "-metadata", "album=Compact Sessions", "-metadata:s:v:0", "comment=Cover (front)", str(audio))
    command(*prefix, "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=24",
            "-i", str(plain), "-map", "0:v", "-map", "1:a", "-shortest", "-c:a", "aac",
            "-c:v", "libx264", "-threads", "1", "-pix_fmt", "yuv420p", str(video))
    for path in (audio, plain, cover, video):
        provenance[str(path.relative_to(audio.parent))] = digest(path)


def lyrics_fixtures(ffmpeg, audio, provenance):
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    extras = audio.parent / "extras"
    extras.mkdir()
    base = extras / "lyrics-missing.mp3"
    plain = extras / "lyrics-plain.mp3"
    malformed = extras / "lyrics-malformed.mp3"
    cover = audio.parent / "assets" / "lyrics-cover.jpg"
    cover.parent.mkdir()
    command(*prefix, "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=30",
            "-c:a", "libmp3lame", "-b:a", "64k", "-fflags", "+bitexact", str(base))
    command(*prefix, "-f", "lavfi", "-i", "color=c=0x163065:s=512x512:r=1",
            "-vf", "drawbox=x=48:y=48:w=416:h=416:c=0x2563eb:t=14,"
                   "drawbox=x=112:y=112:w=288:h=288:c=0x0ea5e9:t=fill",
            "-frames:v", "1", "-threads", "1", str(cover))
    command(*prefix, "-i", str(base), "-i", str(cover), "-map", "0:a", "-map", "1:v",
            "-c", "copy", "-id3v2_version", "3", "-disposition:v:0", "attached_pic",
            "-metadata", "title=Neon Skyline", "-metadata", "artist=The Wander Club",
            "-metadata", "album=Sidecar Sessions", "-metadata:s:v:0", "comment=Cover (front)", str(audio))
    command(*prefix, "-i", str(base), "-c", "copy", "-id3v2_version", "3",
            "-metadata", "title=Boulevard Nights", "-metadata", "artist=The Wander Club",
            "-metadata", "album=Plain Sessions", str(plain))
    command(*prefix, "-i", str(base), "-c", "copy", "-id3v2_version", "3",
            "-metadata", "title=Static Signal", "-metadata", "artist=The Wander Club",
            "-metadata", "album=Malformed Test", str(malformed))

    synced_lrc = audio.with_suffix(".lrc")
    synced_lrc.write_text(
        "[ti:Neon Skyline]\n"
        "[ar:The Wander Club]\n"
        "[al:Sidecar Sessions]\n"
        "[bad:tag]ignored malformed line\n"
        "[00:00.20]City lights blur into the rain\n"
        "[00:01.00]Every window holds a name\n"
        "[00:02.00]We were chasing something bright\n"
        "[00:03.00]A neon skyline out of sight\n"
        "[00:04.00]Hold the night a little longer\n"
        "[00:05.00]Every heartbeat pulling stronger\n"
        "[00:06.00]Down the avenue we go\n"
        "[00:07.00]Where the quiet rivers flow\n"
        "[00:08.00]\n"
        "[00:09.00]Signals glowing through the mist\n"
        "[00:10.50]Names we never crossed or missed\n"
        "[00:12.00]Footsteps echo down the lane\n"
        "[00:13.50]Silver ribbons in the rain\n"
        "[00:15.00]Keep the radio on low\n"
        "[00:16.50]Watch the midnight traffic slow\n"
        "[00:18.00]Every corner turns to gold\n"
        "[00:20.00]Stories waiting to be told\n"
        "[00:22.00]Until the morning skies unfold\n",
        encoding="utf-8",
    )
    plain_lrc = plain.with_suffix(".lrc")
    plain_lrc.write_text(
        "Wander down the boulevard\n"
        "Counting every falling star\n"
        "Nothing here but you and me\n"
        "And the hum of the city endlessly\n"
        "Quiet lights along the shore\n"
        "Echoes fading from before\n",
        encoding="utf-8",
    )
    malformed_lrc = malformed.with_suffix(".lrc")
    malformed_lrc.write_bytes(b"\xff\xfe\x00\x01corrupt-lrc-bytes")

    for path in (audio, synced_lrc, plain, plain_lrc, malformed, malformed_lrc, base, cover):
        provenance[str(path.relative_to(audio.parent))] = digest(path)


def lyrics_lookup_fixtures(ffmpeg, audio, provenance):
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    extras = audio.parent / "extras"
    extras.mkdir()
    base = audio.parent / "assets" / "lookup-base.mp3"
    cover = audio.parent / "assets" / "lookup-cover.jpg"
    cover.parent.mkdir()
    command(*prefix, "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=30",
            "-c:a", "libmp3lame", "-b:a", "64k", "-fflags", "+bitexact", str(base))
    command(*prefix, "-f", "lavfi", "-i", "color=c=0x163065:s=512x512:r=1",
            "-vf", "drawbox=x=48:y=48:w=416:h=416:c=0x2563eb:t=14,"
                   "drawbox=x=112:y=112:w=288:h=288:c=0x0ea5e9:t=fill",
            "-frames:v", "1", "-threads", "1", str(cover))

    tracks = [
        (audio, "Slow Signal", "Fixture Band", "Lookup Sessions", True),
        (extras / "lyrics-lookup-synced.mp3", "Midnight Echo", "Fixture Band", "Lookup Sessions", True),
        (extras / "lyrics-lookup-fuzzy-plain.mp3", "Harbor Drift", "Fixture Band", "Wrong Album Tag", False),
        (extras / "lyrics-lookup-instrumental.mp3", "Glass Horizon", "Fixture Band", "Lookup Sessions", True),
        (extras / "lyrics-lookup-miss.mp3", "Lost Transmission", "Fixture Band", "Lookup Sessions", True),
        (extras / "lyrics-lookup-timeout.mp3", "Stalled Relay", "Fixture Band", "Lookup Sessions", False),
        (extras / "lyrics-lookup-sidecar.mp3", "Midnight Echo", "Fixture Band", "Lookup Sessions", False),
    ]
    recorded = [cover]
    for path, title, artist, album, with_cover in tracks:
        if with_cover:
            command(*prefix, "-i", str(base), "-i", str(cover), "-map", "0:a", "-map", "1:v",
                    "-c", "copy", "-id3v2_version", "3", "-disposition:v:0", "attached_pic",
                    "-metadata", f"title={title}", "-metadata", f"artist={artist}",
                    "-metadata", f"album={album}", "-metadata:s:v:0", "comment=Cover (front)", str(path))
        else:
            command(*prefix, "-i", str(base), "-c", "copy", "-id3v2_version", "3",
                    "-metadata", f"title={title}", "-metadata", f"artist={artist}",
                    "-metadata", f"album={album}", str(path))
        recorded.append(path)

    sidecar_lrc = (extras / "lyrics-lookup-sidecar.mp3").with_suffix(".lrc")
    sidecar_lrc.write_text(
        "[00:01.00]Sidecar always wins over cache\n"
        "[00:04.00]Zero network requests allowed\n",
        encoding="utf-8",
    )
    recorded.append(sidecar_lrc)
    for path in recorded:
        provenance[str(path.relative_to(audio.parent))] = digest(path)


def karaoke_fixtures(ffmpeg, audio, provenance):
    """The song, a second file whose job fails, a third whose job has no vocals stem, a fourth
    whose live progress socket drops mid-job, and the instrumental and vocals stems the fake
    service returns."""
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    extras = audio.parent / "extras"
    assets = audio.parent / "assets"
    extras.mkdir()
    assets.mkdir()
    tracks = [
        (audio, "sine=frequency=440:sample_rate=44100:duration=40", "Karaoke Fixture"),
        (extras / "karaoke-fail.mp3", "sine=frequency=550:sample_rate=44100:duration=40", "Broken Fixture"),
        (extras / "karaoke-novocals.mp3", "sine=frequency=495:sample_rate=44100:duration=40", "No Vocals Fixture"),
        (extras / "karaoke-drop.mp3", "sine=frequency=605:sample_rate=44100:duration=40", "Drop Fixture"),
        (assets / "karaoke-instrumental.mp3", "sine=frequency=330:sample_rate=44100:duration=40", "Instrumental"),
        (assets / "karaoke-vocals.mp3", "sine=frequency=880:sample_rate=44100:duration=40", "Vocals"),
    ]
    for path, source, title in tracks:
        if path.suffix == ".flac":
            # Quiet 24-bit audio with enough entropy to exercise upload preparation.
            source = "anoisesrc=sample_rate=192000:duration=40:seed=13:amplitude=0.001"
            codec = ["-ac", "2", "-c:a", "flac", "-sample_fmt", "s32"]
        else:
            codec = ["-c:a", "libmp3lame", "-b:a", "64k", "-id3v2_version", "3"]
        command(*prefix, "-f", "lavfi", "-i", source, *codec,
                "-fflags", "+bitexact", "-metadata", f"title={title}",
                "-metadata", "artist=Fixture Band", "-metadata", "album=Karaoke Sessions", str(path))
        provenance[str(path.relative_to(audio.parent))] = digest(path)


KARAOKE_SERVICE_TOKEN = "verify-service-token-4f2a"

KARAOKE_LYRICS = "".join(f"[00:{second:02d}.00]{text}\n" for second, text in [
    (1, "Lights go down across the stage"), (4, "Every voice is ringing clear"),
    (7, "Turn the page and sing along"), (10, "Hold the note and draw it near"),
    (13, "Echoes rolling through the hall"), (16, "Every chorus finds its way"),
    (19, "Sing it louder, one and all"), (22, "Until the break of day"),
])


WEBSOCKET_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def websocket_text_frame(payload):
    """One unmasked server text frame."""
    data = json.dumps(payload).encode("utf-8")
    if len(data) < 126:
        header = bytes([0x81, len(data)])
    else:
        header = bytes([0x81, 126]) + len(data).to_bytes(2, "big")
    return header + data


@contextmanager
def karaoke_fixture(video, folder, live=False):
    """A loopback fake of the karaoke service API that OK Player calls. With `live`, it also
    serves the service's per-job progress WebSocket (`/ws/{id}`); otherwise the upgrade gets a
    404, as from a service or proxy without it, and the player polls."""
    import base64
    import re
    import socket

    instrumental = (video.parent / "assets" / "karaoke-instrumental.mp3").read_bytes()
    vocals = (video.parent / "assets" / "karaoke-vocals.mp3").read_bytes()
    requests = []
    jobs = {}
    lock = Lock()
    release = Event()
    stopping = Event()
    ws_refused = Event()

    def live_stage(job_id, elapsed):
        job = jobs[job_id]
        if job["cancelled"]:
            return "cancelled", 40, None, None
        if elapsed < 0.3:
            return "queued", 0, None, None
        if job["title"] == "Broken Fixture":
            return "failed", 40, None, "Separation failed on the GPU worker (fixture)"
        if release.is_set() and job["title"] != "Drop Fixture" and elapsed >= 1.2:
            return "completed", 100, None, None
        return "separating", 40, "Separating stems (fixture)", None

    def job_json(job_id):
        job = jobs[job_id]
        status, progress, note, error = "separating", 40, "Separating stems (fixture)", None
        if job["polls"] == 0:
            status, progress, note = "queued", 0, None
        elif job["title"] == "Broken Fixture":
            status, error = "failed", "Separation failed on the GPU worker (fixture)"
        elif job["cancelled"]:
            status = "cancelled"
        elif release.is_set() and job["polls"] >= 2:
            status, progress, note = "completed", 100, None
        return {"id": job_id, "job_token": f"tok{job_id}", "status": status, "progress": progress,
                "stage_note": note, "error": error, "title": job["title"], "artifacts": []}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def send_body(self, status, body, content_type):
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def send_json(self, status, payload):
            self.send_body(status, json.dumps(payload).encode("utf-8"), "application/json")

        def note(self, kind, **extra):
            with lock:
                requests.append({"kind": kind, "path": urlsplit(self.path).path,
                                 "user_agent": self.headers.get("User-Agent", ""),
                                 "authorization": self.headers.get("Authorization", ""), **extra})

        def do_POST(self):
            path = urlsplit(self.path).path
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else b""
            if path == "/jobs/upload":
                match = re.search(rb'name="title"\r\n\r\n(.*?)\r\n', body)
                title = match.group(1).decode("utf-8") if match else ""
                with lock:
                    job_id = len(jobs) + 1
                    jobs[job_id] = {"title": title, "polls": 0, "cancelled": False,
                                    "ws_connections": 0, "ws_frames": 0, "ws_dropped": False}
                    payload = job_json(job_id)
                compact = video.suffix == ".flac" and title == "Karaoke Fixture"
                filename = b"upload.m4a" if compact else b"upload.mp3"
                self.note("upload", title=title, bytes=length,
                          chunked="chunked" in self.headers.get("Transfer-Encoding", ""),
                          has_file=b'name="file"; filename="' + filename + b'"' in body,
                          compact_audio=compact and b"ftypM4A" in body and b"mp4a" in body
                          and length < 2_000_000 and length < video.stat().st_size)
                self.send_json(201, payload)
                return
            match = re.fullmatch(r"/jobs/(\d+)/cancel", path)
            if match and int(match.group(1)) in jobs:
                with lock:
                    jobs[int(match.group(1))]["cancelled"] = True
                    payload = job_json(int(match.group(1)))
                self.note("cancel", job=int(match.group(1)))
                self.send_json(200, payload)
                return
            self.send_json(404, {"detail": "not found"})

        def serve_progress_socket(self, job_id):
            """The service's per-job live progress feed: replay, stage changes, heartbeats."""
            key = self.headers.get("Sec-WebSocket-Key", "")
            accept = base64.b64encode(hashlib.sha1((key + WEBSOCKET_GUID).encode()).digest()).decode()
            # Written by hand: BaseHTTPRequestHandler answers in HTTP/1.0, which no WebSocket
            # client accepts for an upgrade.
            self.wfile.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                              f"Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").encode())
            self.wfile.flush()
            self.close_connection = True
            with lock:
                jobs[job_id]["ws_connections"] += 1
            self.note("ws", job=job_id)
            connection = self.connection
            connection.settimeout(0.1)
            opened = time.monotonic()
            sent = None
            beat = opened
            try:
                while not stopping.is_set():
                    now = time.monotonic()
                    with lock:
                        stage = live_stage(job_id, now - opened)
                        title = jobs[job_id]["title"]
                    status, progress, note, error = stage
                    if stage != sent:
                        connection.sendall(websocket_text_frame({
                            "type": "stage_change", "job_id": job_id, "status": status, "progress": progress,
                            "stage_note": note, "error": error, "ts": "2026-12-05T00:00:00+00:00"}))
                        sent, beat = stage, now
                        with lock:
                            jobs[job_id]["ws_frames"] += 1
                        if status in {"completed", "failed", "cancelled"}:
                            connection.sendall(bytes([0x88, 0x02, 0x03, 0xE8]))
                            break
                    elif now - beat >= 1.0:
                        connection.sendall(websocket_text_frame({
                            "type": "heartbeat", "job_id": job_id, "status": status, "progress": progress,
                            "ts": "2026-12-05T00:00:01+00:00"}))
                        beat = now
                        with lock:
                            jobs[job_id]["ws_frames"] += 1
                    if title == "Drop Fixture" and status == "separating" and now - opened >= 1.5:
                        # The socket dies mid-job without a close frame.
                        with lock:
                            jobs[job_id]["ws_dropped"] = True
                        self.note("ws_drop", job=job_id)
                        connection.shutdown(socket.SHUT_RDWR)
                        return
                    try:
                        data = connection.recv(4096)
                    except socket.timeout:
                        continue
                    if not data or data[0] & 0x0F == 0x8:
                        break
            except OSError:
                pass

        def do_GET(self):
            path = urlsplit(self.path).path
            match = re.fullmatch(r"/ws/(\d+)", path)
            if (live and match and int(match.group(1)) in jobs
                    and self.headers.get("Upgrade", "").lower() == "websocket"):
                if ws_refused.is_set():
                    self.note("ws_refused", job=int(match.group(1)))
                    self.send_json(404, {"detail": "Not Found"})
                    return
                self.serve_progress_socket(int(match.group(1)))
                return
            if path in {"/control/refuse-ws", "/control/accept-ws"}:
                (ws_refused.set if path == "/control/refuse-ws" else ws_refused.clear)()
                self.send_response(204)
                self.end_headers()
                return
            if path == "/control/stats":
                with lock:
                    payload = {str(job_id): {key: job[key] for key in (
                        "title", "polls", "cancelled", "ws_connections", "ws_frames", "ws_dropped")}
                        for job_id, job in jobs.items()}
                self.send_json(200, payload)
                return
            if path == "/me":
                # The service's identity endpoint: only the configured service token is trusted.
                authorized = self.headers.get("Authorization", "") == f"Bearer {KARAOKE_SERVICE_TOKEN}"
                self.note("me", status=200 if authorized else 401)
                if authorized:
                    self.send_json(200, {"subject": "fixture-machine", "email": None, "display_name": None,
                                         "state": "machine_bearer", "is_admin": True})
                else:
                    self.send_json(401, {"detail": "authentication required"})
                return
            if path == "/control/release":
                release.set()
                self.send_response(204)
                self.end_headers()
                return
            match = re.fullmatch(r"/jobs/(\d+)/status", path)
            if match and int(match.group(1)) in jobs:
                with lock:
                    jobs[int(match.group(1))]["polls"] += 1
                    payload = job_json(int(match.group(1)))
                self.note("status", job=int(match.group(1)), status=payload["status"])
                self.send_json(200, payload)
                return
            match = re.fullmatch(r"/share/tok(\d+)/([a-z0-9.]+)", path)
            if match:
                self.note("artifact", job=int(match.group(1)), name=match.group(2))
                if match.group(2) == "karaoke.mp3":
                    self.send_body(200, instrumental, "audio/mpeg")
                    return
                with lock:
                    title = jobs.get(int(match.group(1)), {}).get("title")
                if match.group(2) == "vocals.mp3" and title != "No Vocals Fixture":
                    self.send_body(200, vocals, "audio/mpeg")
                    return
                if match.group(2) == "lyrics.lrc":
                    self.send_body(200, KARAOKE_LYRICS.encode("utf-8"), "text/plain; charset=utf-8")
                    return
            self.send_json(404, {"detail": "artifact not found"})

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            release.set()
            stopping.set()
            server.shutdown()
            thread.join()
            with lock:
                (folder / "karaoke-loopback.json").write_text(json.dumps(requests, indent=2) + "\n")


def queue_fixtures(ffmpeg, temporary, scenario, provenance):
    folder = temporary / "episodes"
    folder.mkdir()
    bars = ",".join(f"drawbox=x={160 * column}:y=0:w=160:h=540:color={color}:t=fill"
                    for column, color in enumerate(("0xff1900", "0x00da00", "0xffeb00", "0x1414f8",
                                                    "0xff00ff", "0x00deec")))
    video = folder / "S01E01.mp4"
    command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", f"color=c=black:s=960x540:r=24:d=18,{bars}",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-threads", "1",
            "-fflags", "+bitexact", "-flags", "+bitexact", "-movflags", "+faststart", str(video))
    provenance["episodes/S01E01.mp4"] = digest(video)
    if scenario != "queue-single":
        for name in ("S01E02.mp4", "S01E03.mp4"):
            (folder / name).write_bytes(video.read_bytes())
            provenance[f"episodes/{name}"] = digest(folder / name)
    extra = temporary / "S01E04.mp4"
    extra.write_bytes(video.read_bytes())
    provenance[extra.name] = digest(extra)
    return video


def queue_modes_fixtures(ffmpeg, temporary, provenance):
    folder = temporary / "modes"
    folder.mkdir()
    clips = (
        (folder / "modes-a.mp4", "modes/modes-a.mp4", "0x2563eb"),
        (folder / "modes-b.mp4", "modes/modes-b.mp4", "0x16a34a"),
        (temporary / "modes-url.mp4", "modes-url.mp4", "0xd97706"),
    )
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    for clip, key, color in clips:
        command(*prefix, "-f", "lavfi", "-i", f"color=c={color}:s=960x540:r=24:d=4",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
                "-g", "12", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                "-movflags", "+faststart", str(clip))
        provenance[key] = digest(clip)
    bad = folder / "bad.m3u"
    bad.write_text("#EXTM3U\n", encoding="utf-8")
    provenance["modes/bad.m3u"] = digest(bad)
    return folder / "modes-a.mp4"


def playback_settings_fixtures(ffmpeg, temporary, provenance):
    folder = temporary / "playback"
    folder.mkdir()
    eligible = folder / "playback-eligible.mp4"
    ineligible = folder / "playback-ineligible.mp4"
    command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "color=c=0x1e293b:s=320x180:r=24:d=60",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
            "-g", "12", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
            "-movflags", "+faststart", str(eligible))
    os.link(eligible, ineligible)
    provenance["playback/playback-eligible.mp4"] = digest(eligible)
    provenance["playback/playback-ineligible.mp4"] = digest(ineligible)
    return eligible


def subtitle_extended_fixtures(ffmpeg, temporary, provenance):
    folder = temporary / "subtitles-extended"
    folder.mkdir()
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    codec = ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
             "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
             "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact"]
    no_subs = folder / "no-subtitles.mp4"
    command(*prefix, "-f", "lavfi", "-i", "color=c=0x383838:s=640x360:r=24:d=24",
            *codec, "-movflags", "+faststart", str(no_subs), timeout=120)
    provenance["subtitles-extended/no-subtitles.mp4"] = digest(no_subs)

    en_srt = temporary / "ext-en.srt"
    en_srt.write_text(
        "1\n00:00:01,000 --> 00:00:07,500\nALPHA OPENING CAPTION\n\n"
        "2\n00:00:08,000 --> 00:00:14,000\nBETA SECOND LINE\n\n"
        "3\n00:00:16,000 --> 00:00:22,000\nGAMMA FINAL LINE\n\n",
        encoding="utf-8",
    )
    ru_srt = temporary / "ext-ru.srt"
    ru_srt.write_text(
        "1\n00:00:01,000 --> 00:00:12,000\nRUSSIAN FIRST LINE\n\n"
        "2\n00:00:13,000 --> 00:00:22,000\nRUSSIAN SECOND LINE\n\n",
        encoding="utf-8",
    )
    dual = folder / "subtitle-extended.mkv"
    command(*prefix, "-i", str(no_subs), "-i", str(en_srt), "-i", str(ru_srt),
            "-map", "0:v", "-map", "1:s", "-map", "2:s",
            "-c:v", "copy", "-c:s", "srt", "-fflags", "+bitexact",
            "-metadata:s:s:0", "language=eng", "-metadata:s:s:1", "language=rus",
            "-disposition:s:0", "default", str(dual), timeout=120)
    provenance["subtitles-extended/subtitle-extended.mkv"] = digest(dual)

    searchable = folder / "searchable-external.srt"
    searchable.write_text(
        "1\n00:00:01,000 --> 00:00:05,000\nDawn over the harbor\n\n"
        "2\n00:00:07,000 --> 00:00:12,000\nLighthouse beacon flashes\n\n"
        "3\n00:00:15,000 --> 00:00:21,000\nHarbor ferry arrives\n\n",
        encoding="utf-8",
    )
    provenance["subtitles-extended/searchable-external.srt"] = digest(searchable)

    native_ass = folder / "authored-native.ass"
    native_ass.write_text(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 640\nPlayResY: 360\n\n"
        "[V4+ Styles]\n"
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, "
        "Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, "
        "Alignment, MarginL, MarginR, MarginV, Encoding\n"
        "Style: Default,Arial,24,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n"
        "[Events]\n"
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
        "Dialogue: 0,0:00:01.00,0:00:22.00,Default,,0,0,0,,NATIVE ASS LINE\n",
        encoding="utf-8",
    )
    provenance["subtitles-extended/authored-native.ass"] = digest(native_ass)

    unsearched = folder / "unsearched-external.vtt"
    unsearched.write_text("WEBVTT\n\n00:01.000 --> 00:22.000\nWEBVTT LINE\n", encoding="utf-8")
    provenance["subtitles-extended/unsearched-external.vtt"] = digest(unsearched)
    return dual


def video_settings_fixtures(ffmpeg, video, provenance):
    source = ("color=c=0xb04035:s=960x540:r=24:d=24,"
              "drawbox=x=398:y=130:w=120:h=100:color=0x18d9cc:t=fill,"
              "drawbox=x=680:y=200:w=110:h=140:color=0x606060:t=fill")
    hdr = video.with_name("video-settings-hdr.mp4")
    for path, (primaries, transfer, matrix) in [
        (video, (1, 1, 1)), (hdr, (9, 16, 9)),
    ]:
        # Encode the transfer in the stream's VUI. Some FFmpeg/libx264
        # builds omit these fields when passed only container flags.
        vui = (f"h264_metadata=colour_primaries={primaries}:transfer_characteristics={transfer}"
               f":matrix_coefficients={matrix}")
        command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", source, "-c:v", "libx264", "-preset", "ultrafast",
                "-pix_fmt", "yuv420p", "-threads", "1", "-map_metadata", "-1",
                "-fflags", "+bitexact", "-flags", "+bitexact", "-bsf:v", vui, str(path), timeout=45)
        provenance[path.name] = digest(path)
    second = video.with_name("video-settings-second.mp4")
    os.link(video, second)
    provenance[second.name] = digest(second)


def subtitle_settings_fixtures(ffmpeg, temporary, provenance):
    folder = temporary / "subtitles-settings"
    folder.mkdir()
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    codec = ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
             "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
             "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact"]
    base_mp4 = temporary / "sub-settings-base.mp4"
    command(*prefix, "-f", "lavfi", "-i", "color=c=0x383838:s=640x360:r=24:d=60",
            *codec, "-movflags", "+faststart", str(base_mp4), timeout=120)

    en_srt = temporary / "settings-en.srt"
    en_srt.write_text("1\n00:00:01,000 --> 00:00:58,000\nSETTINGS SUBTITLE SAMPLE LINE\n\n", encoding="utf-8")
    ru_srt = temporary / "settings-ru.srt"
    ru_srt.write_text("1\n00:00:01,000 --> 00:00:58,000\nRUSSIAN SUBTITLE SAMPLE LINE\n\n", encoding="utf-8")

    primary = folder / "settings-subtitles.mkv"
    command(*prefix, "-i", str(base_mp4), "-i", str(en_srt), "-i", str(ru_srt),
            "-map", "0:v", "-map", "1:s", "-map", "2:s",
            "-c:v", "copy", "-c:s", "srt", "-fflags", "+bitexact",
            "-metadata:s:s:0", "language=eng", "-metadata:s:s:1", "language=rus",
            "-disposition:s:0", "default", str(primary), timeout=120)
    provenance["subtitles-settings/settings-subtitles.mkv"] = digest(primary)

    relaunch_fresh = folder / "relaunch-fresh.mkv"
    os.link(primary, relaunch_fresh)
    provenance["subtitles-settings/relaunch-fresh.mkv"] = digest(relaunch_fresh)

    sidecar_clip = folder / "sidecar-clip.mp4"
    os.link(base_mp4, sidecar_clip)
    sidecar_srt = folder / "sidecar-clip.srt"
    sidecar_srt.write_text("1\n00:00:01,000 --> 00:00:25,000\nEXTERNAL SIDECAR LINE\n\n", encoding="utf-8")
    provenance["subtitles-settings/sidecar-clip.mp4"] = digest(sidecar_clip)
    provenance["subtitles-settings/sidecar-clip.srt"] = digest(sidecar_srt)
    return primary


def chapters_fixtures(ffmpeg, temporary, scenario_id, provenance):
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    if scenario_id == "chapters-panel":
        folder = temporary / "chapters"
        folder.mkdir()
        chaptered = folder / "01-chaptered.mkv"
        chapterless = folder / "02-chapterless.mp4"
        meta = temporary / "chapters-panel.ffmetadata"
        meta.write_text(
            ";FFMETADATA1\n"
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=6000\ntitle=Cold Open\n"
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART=6000\nEND=12000\ntitle=Main Titles\n"
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART=12000\nEND=18000\ntitle=The Confrontation\n",
            encoding="utf-8",
        )
        command(*prefix,
                "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=6",
                "-f", "lavfi", "-i", "smptebars=s=640x360:r=24:d=6",
                "-f", "lavfi", "-i", "color=c=0x1e3a5f:s=640x360:r=24:d=6",
                "-i", str(meta),
                "-filter_complex", "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
                "-map", "[v]", "-map_chapters", "3",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
                "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
                "-fflags", "+bitexact", "-flags", "+bitexact",
                str(chaptered), timeout=120)
        command(*prefix,
                "-f", "lavfi", "-i", "smptebars=s=640x360:r=24:d=8",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
                "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
                "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                "-movflags", "+faststart",
                str(chapterless))
        provenance["chapters/01-chaptered.mkv"] = digest(chaptered)
        provenance["chapters/02-chapterless.mp4"] = digest(chapterless)
        return chaptered

    folder = temporary / "bookmarks"
    folder.mkdir()
    clip = folder / "bookmarks-clip.mkv"
    meta = temporary / "bookmarks.ffmetadata"
    meta.write_text(
        ";FFMETADATA1\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=9000\ntitle=Opening\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=9000\nEND=18000\ntitle=Second Act\n",
        encoding="utf-8",
    )
    command(*prefix,
            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=6",
            "-f", "lavfi", "-i", "smptebars=s=640x360:r=24:d=6",
            "-f", "lavfi", "-i", "color=c=0x1e3a5f:s=640x360:r=24:d=6",
            "-i", str(meta),
            "-filter_complex", "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
            "-map", "[v]", "-map_chapters", "3",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
            "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
            "-fflags", "+bitexact", "-flags", "+bitexact",
            str(clip), timeout=120)
    provenance["bookmarks/bookmarks-clip.mkv"] = digest(clip)
    return clip


def seek_details_fixtures(ffmpeg, temporary, scenario_id, provenance):
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    meta = temporary / f"{scenario_id}.ffmetadata"
    meta.write_text(
        ";FFMETADATA1\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=6000\ntitle=Cold Open\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=6000\nEND=12000\ntitle=Main Titles\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=12000\nEND=18000\ntitle=The Confrontation\n",
        encoding="utf-8",
    )
    if scenario_id == "chapter-thumbnails":
        folder = temporary / "seek-thumbnails"
        folder.mkdir()
        chaptered = folder / "chapter-thumbnails.mkv"
        stream_mp4 = folder / "stream.mp4"
        command(*prefix,
                "-f", "lavfi", "-i", "color=c=0xc82828:s=640x360:r=24:d=6",
                "-f", "lavfi", "-i", "color=c=0x20a040:s=640x360:r=24:d=6",
                "-f", "lavfi", "-i", "color=c=0x2860d8:s=640x360:r=24:d=6",
                "-i", str(meta),
                "-filter_complex", "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
                "-map", "[v]", "-map_chapters", "3",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
                "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
                "-fflags", "+bitexact", "-flags", "+bitexact",
                str(chaptered), timeout=120)
        command(*prefix,
                "-f", "lavfi", "-i", "smptebars=s=640x360:r=24:d=16",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
                "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
                "-map_metadata", "-1", "-fflags", "+bitexact", "-flags", "+bitexact",
                "-movflags", "+faststart",
                str(stream_mp4), timeout=120)
        provenance["seek-thumbnails/chapter-thumbnails.mkv"] = digest(chaptered)
        provenance["seek-thumbnails/stream.mp4"] = digest(stream_mp4)
        return chaptered

    folder = temporary / "seek-ab"
    folder.mkdir()
    chaptered = folder / "seek-ab.mkv"
    live_ts = folder / "live.ts"
    command(*prefix,
            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=6",
            "-f", "lavfi", "-i", "smptebars=s=640x360:r=24:d=6",
            "-f", "lavfi", "-i", "color=c=0x1e3a5f:s=640x360:r=24:d=6",
            "-i", str(meta),
            "-filter_complex", "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
            "-map", "[v]", "-map_chapters", "3",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
            "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
            "-fflags", "+bitexact", "-flags", "+bitexact",
            str(chaptered), timeout=120)
    command(*prefix,
            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=10",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-threads", "1",
            "-g", "12", "-keyint_min", "12", "-sc_threshold", "0",
            "-f", "mpegts",
            str(live_ts), timeout=120)
    provenance["seek-ab/seek-ab.mkv"] = digest(chaptered)
    provenance["seek-ab/live.ts"] = digest(live_ts)
    return chaptered


def audio_settings_fixtures(ffmpeg, video, provenance):
    command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=18",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=18",
            "-f", "lavfi", "-i", "aevalsrc=0.07*sin(2*PI*480*t)|0.07*sin(2*PI*520*t)|0|0|0|0:s=48000:d=18:c=5.1",
            "-map", "0:v", "-map", "1:a", "-map", "2:a",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "ultrafast", "-threads", "1",
            "-c:a", "aac", "-ac:a:0", "2", "-metadata:s:a:0", "language=eng", "-metadata:s:a:0", "title=Stereo",
            "-metadata:s:a:1", "language=jpn", "-metadata:s:a:1", "title=Surround",
            "-metadata", "REPLAYGAIN_TRACK_GAIN=-6.00 dB", "-metadata", "REPLAYGAIN_TRACK_PEAK=0.5",
            "-disposition:a:0", "default", "-disposition:a:1", "0", str(video), timeout=30)
    second = video.with_name("audio-settings-second.mkv")
    second.write_bytes(video.read_bytes())
    for path in (video, second):
        provenance[path.name] = digest(path)


def media_information_fixtures(ffmpeg, video, provenance):
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    second = video.with_name("media-information-next.mp4")
    meta = video.with_suffix(".ffmetadata")
    meta.write_text(
        ";FFMETADATA1\n"
        "title=Media Information Fixture\n"
        "comment=https://media-info-private.invalid/watch?token=fixture-token\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=20000\ntitle=Opening\n"
        "[CHAPTER]\nTIMEBASE=1/1000\nSTART=20000\nEND=45000\ntitle=Closing\n",
        encoding="utf-8",
    )
    english = video.with_name("information-en.srt")
    french = video.with_name("information-fr.srt")
    for subtitle, cue in [(english, "English fixture"), (french, "French fixture")]:
        subtitle.write_text(f"1\n00:00:01,000 --> 00:00:38,000\n{cue}\n\n", encoding="utf-8")
    command(*prefix,
            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=45",
            "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=45",
            "-f", "lavfi", "-i", "sine=frequency=900:sample_rate=48000:duration=45",
            "-i", str(english), "-i", str(french), "-i", str(meta),
            "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:s", "-map", "4:s",
            "-map_metadata", "5", "-map_chapters", "5",
            "-c:v", "libx264", "-pix_fmt", "yuv420p10le", "-preset", "ultrafast", "-threads:v", "1",
            "-vf", "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
            "-x264-params", "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
            "-color_primaries", "bt2020", "-colorspace", "bt2020nc", "-color_trc", "smpte2084",
            "-c:a", "pcm_s16le", "-c:s", "srt",
            "-metadata:s:a:0", "title=Main Audio", "-metadata:s:a:0", "language=eng",
            "-metadata:s:a:1", "title=Commentary", "-metadata:s:a:1", "language=fra",
            "-metadata:s:s:0", "language=eng", "-metadata:s:s:1", "language=fra",
            "-disposition:a:0", "default", "-disposition:s:0", "default",
            "-fflags", "+bitexact", str(video), timeout=120)
    command(*prefix, "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=15",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "ultrafast", "-threads:v", "1",
            "-x264-params", "colorprim=bt709:transfer=bt709:colormatrix=bt709",
            "-color_primaries", "bt709", "-colorspace", "bt709", "-color_trc", "bt709",
            "-map_metadata", "-1", "-fflags", "+bitexact", str(second), timeout=120)
    for item in (meta, english, french, video, second):
        provenance[item.name] = digest(item)


def track_fixtures(ffmpeg, video, provenance):
    # Saturated bars keep neutral-white subtitle glyphs independently measurable. They follow the colour
    # wheel: where two of them meet the picture mixes them, and yellow beside blue gave a line that was
    # nearly white (#1938).
    bars = ",".join(f"drawbox=x={320 * column}:y=0:w=320:h=1080:color={color}:t=fill"
                    for column, color in enumerate(("0xff1900", "0xffeb00", "0x00da00", "0x00deec",
                                                    "0x1414f8", "0xff00ff")))
    sources = ["-f", "lavfi", "-i", f"color=c=black:s=1920x1080:r=24:d=18,{bars}"]
    subtitles = []
    for name, text in (("embedded-en", "EMBEDDED EN line one"), ("embedded-ru", "RU"),
                       ("added-external", "ADDED EXTERNAL subtitle")):
        subtitle = video.with_name(name + ".srt")
        subtitle.write_text(f"1\n00:00:01,000 --> 00:00:17,500\n{text}\n\n", encoding="utf-8")
        provenance[subtitle.name] = digest(subtitle)
        subtitles.append(subtitle)

    codec = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "ultrafast", "-threads", "2",
             "-g", "24", "-fflags", "+bitexact", "-flags", "+bitexact"]
    prefix = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error"]
    no_audio = video.with_name("video-only.mp4")
    command(*prefix, *sources, *codec, str(no_audio), timeout=120)
    provenance[no_audio.name] = digest(no_audio)
    command(*prefix, "-i", str(no_audio),
            "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=18",
            "-f", "lavfi", "-i", "sine=frequency=900:sample_rate=48000:duration=18",
            "-i", str(subtitles[0]), "-i", str(subtitles[1]),
            "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:s", "-map", "4:s",
            "-c:v", "copy", "-c:a", "aac", "-c:s", "srt", "-fflags", "+bitexact",
            "-metadata:s:a:0", "title=Low 300Hz", "-metadata:s:a:0", "language=eng",
            "-metadata:s:a:1", "title=High 900Hz", "-metadata:s:a:1", "language=rus",
            "-metadata:s:s:0", "language=eng", "-metadata:s:s:1", "language=rus",
            "-disposition:a:0", "default", "-disposition:s:0", "default", str(video), timeout=120)
    provenance[video.name] = digest(video)


def prepare_app(args, temporary, receipt):
    if not args.app and not args.zip:
        build = temporary / "build"
        if not os.environ.get("OKP_MPV_PREFIX"):
            raise ValueError("Set OKP_MPV_PREFIX to build, or provide --app or --zip")
        command(ROOT / "scripts/build-macos-preview.sh", timeout=2400,
                env={**os.environ, "OKP_MACOS_OUTPUT": str(build),
                     "CARGO_TARGET_DIR": str(temporary / "cargo")})
        args.zip = build / ARCHIVE
    relocated = temporary / "relocated"
    relocated.mkdir(mode=0o700)
    if args.zip:
        receipt["app_zip_sha256"] = digest(args.zip)
        command("ditto", "-x", "-k", args.zip, relocated)
    app = relocated / "OK Player.app"
    if args.app:
        command("ditto", args.app, app)
    executable = app / "Contents/MacOS/ok-player"
    if not executable.is_file():
        raise ValueError("The app is missing Contents/MacOS/ok-player")
    command("codesign", "--verify", "--deep", "--strict", app)
    receipt["executable_sha256"] = digest(executable)
    with (app / "Contents/Info.plist").open("rb") as stream:
        plist = plistlib.load(stream)
    if plist["CFBundleIdentifier"] != PLAYER_BUNDLE_ID:
        raise ValueError("Unexpected bundle identifier")
    if plist.get("OKPPackageKind") != "ZIP preview":
        raise ValueError("The packaged app is missing the ZIP delivery marker")
    if is_unified(args.scenario) and (
            plist.get("OKPUpdateSigningMode") not in {"ad-hoc", "self-signed"}
            or plist.get("CFBundleExecutable") != executable.name
            or executable.resolve(strict=True) != temporary.resolve() / "relocated/OK Player.app/Contents/MacOS/ok-player"):
        raise ValueError("Expected the executable inside the relocated OK Player ZIP")
    receipt["bundle_revision"] = plist["OKPSourceRevision"]
    receipt["bundle_source_sha"] = plist["OKPSourceSHA"]
    receipt["bundle_version"] = plist["CFBundleShortVersionString"]
    receipt["bundle_build"] = plist["CFBundleVersion"]
    if args.source_sha and args.source_sha != plist["OKPSourceSHA"]:
        raise ValueError("Bundle revision does not match the requested Forgejo SHA")
    return executable



def frontmost_bundle():
    app = command("/usr/bin/lsappinfo", "front", capture_output=True, text=True).stdout.strip()
    info = command("/usr/bin/lsappinfo", "info", "-only", "bundleID", app,
                   capture_output=True, text=True).stdout.strip()
    _, _, bundle_id = info.partition("=")
    return bundle_id.strip().strip('"') or app


def pids_for_executable(executable):
    processes = command("/bin/ps", "-axww", "-o", "pid=,command=",
                        capture_output=True, text=True).stdout
    paths = {str(executable), str(executable.resolve())}
    pids = []
    for line in processes.splitlines():
        pid, _, invocation = line.strip().partition(" ")
        invocation = invocation.lstrip()
        if any(invocation == path or invocation.startswith(path + " ") for path in paths):
            pids.append(int(pid))
    return pids


def run_background_launch(executable, video, seconds, evidence):
    # Verification mode explicitly activates OK Player. Use the production
    # app bundle through Launch Services for both background and ordinary open.
    app = executable.parents[2]
    foreground = "com.apple.TextEdit"
    command("/usr/bin/open", "-b", foreground)
    for _ in range(50):
        if frontmost_bundle() == foreground:
            break
        time.sleep(0.2)
    else:
        raise ValueError("TextEdit did not become frontmost before background launch")
    if pids_for_executable(executable):
        raise ValueError("The relocated app is already running")
    evidence.update(baseline=foreground, samples=[], media_opened=False, alive_at_end=False,
                    foreground_reopen=False, assertion_failures=[])
    failures = evidence["assertion_failures"]
    fixture_paths = {f"n{video}", f"n{video.resolve()}"}
    started = time.monotonic()
    try:
        command("/usr/bin/open", "-g", "-j", "-a", app, video)
        for second in range(seconds + 1):
            time.sleep(max(0, started + second - time.monotonic()))
            bundle_id = frontmost_bundle()
            evidence["samples"].append({"second": second, "bundle_id": bundle_id})
            print(f"background-launch t={second}s frontmost={bundle_id}", flush=True)
            if bundle_id == PLAYER_BUNDLE_ID:
                failures.append("OK Player became frontmost during background launch")
                return
            pids = pids_for_executable(executable)
            if len(pids) == 1 and not evidence["media_opened"]:
                opened = subprocess.run(
                    ["/usr/sbin/lsof", "-a", "-p", str(pids[0]), "-Fn", "--", video],
                    capture_output=True, text=True, timeout=5)
                if opened.returncode == 0 and fixture_paths.intersection(opened.stdout.splitlines()):
                    evidence.update(media_opened=True, pid=pids[0])
        evidence["alive_at_end"] = pids == [evidence.get("pid")]
        if not evidence["media_opened"]:
            failures.append("OK Player never opened the rotated HEVC fixture")
        elif not evidence["alive_at_end"]:
            failures.append("The player that opened the fixture exited before the end of the observation")
        if failures:
            return
        command("/usr/bin/open", "-a", app, video)
        for _ in range(50):
            if frontmost_bundle() == PLAYER_BUNDLE_ID and pids_for_executable(executable) == pids:
                evidence["foreground_reopen"] = True
                break
            time.sleep(0.2)
        if not evidence["foreground_reopen"]:
            failures.append("A normal Launch Services open did not activate the running player")
    finally:
        for pid in pids_for_executable(executable):
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass


def read_cadence(log):
    samples = []
    if log.is_file():
        for line in log.read_text().splitlines():
            try:
                samples.append(json.loads(line))
            except ValueError:
                pass
    return samples


def cadence_window(samples, spec):
    """The first sample after the warm-up and the first one a full window later."""
    playing = [sample for sample in samples
               if sample.get("status") == "playing" and sample.get("time_pos") is not None
               and "vo_drops" in sample and (not sample["statistics_wanted"] or sample.get("statistics_open"))]
    start = next((sample for sample in playing if sample["time_pos"] >= spec["warmup_seconds"]), None)
    if start is None:
        return None, None
    end = next((sample for sample in playing
                if sample["uptime"] - start["uptime"] >= spec["window_seconds"]), None)
    return start, end


def run_cadence(executable, video, spec, temporary, evidence):
    """Play the fixture in the packaged app, opened the way Finder opens it, and
    derive presented FPS and drop growth from the app's cadence log (#1000)."""
    app = executable.parents[2]
    failures = evidence.setdefault("assertion_failures", [])
    evidence["passes"] = []
    source_fps = spec["source_fps"]
    for case in spec["passes"]:
        if pids_for_executable(executable):
            raise ValueError("The relocated app is already running")
        log = temporary / f"cadence-{case['name']}.jsonl"
        stall = int(case.get("main_stall_ms", 0))
        statistics = bool(case.get("statistics"))
        result = {"name": case["name"], "main_stall_ms": stall, "statistics": statistics}
        evidence["passes"].append(result)
        # A file of its own per pass: History would resume a played path.
        clip = temporary / f"cadence-{case['name']}{video.suffix}"
        shutil.copyfile(video, clip)
        command("/usr/bin/open", "-n", "-a", app,
                "--env", f"OKP_CADENCE_LOG={log}",
                "--env", f"OKP_CADENCE_STATISTICS={1 if statistics else 0}",
                "--env", f"OKP_CADENCE_MAIN_STALL_MS={stall}",
                clip, "--args", "--start-muted")
        deadline = time.monotonic() + spec["warmup_seconds"] + spec["window_seconds"] + 45
        start = end = None
        try:
            while time.monotonic() < deadline:
                time.sleep(0.5)
                samples = read_cadence(log)
                for sample in samples:
                    sample["statistics_wanted"] = statistics
                start, end = cadence_window(samples, spec)
                if end is not None:
                    break
        finally:
            for pid in pids_for_executable(executable):
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            for _ in range(50):
                if not pids_for_executable(executable):
                    break
                time.sleep(0.2)
        samples = read_cadence(log)
        result["samples"] = samples
        if start is None or end is None:
            failures.append(f"{case['name']}: no complete {spec['window_seconds']} s playing window "
                            f"in {len(samples)} cadence samples")
            continue
        elapsed = end["uptime"] - start["uptime"]
        presented = end["presented_frames"] - start["presented_frames"]
        result.update(
            window_start_uptime=start["uptime"], window_seconds=elapsed,
            presented_frames=presented, presented_fps=presented / elapsed,
            playback_rate=(end["time_pos"] - start["time_pos"]) / elapsed,
            vo_drop_delta=end["vo_drops"] - start["vo_drops"],
            decoder_drop_delta=end.get("decoder_drops", 0) - start.get("decoder_drops", 0),
            swaps_match=end["swaps"] == end["presented_frames"],
            hwdec=end.get("hwdec"), video_output=end.get("video_output"),
            screen_max_fps=end.get("screen_max_fps"), source_fps=source_fps,
        )
        print(f"playback-cadence {case['name']}: {presented} frames / {elapsed:.3f} s = "
              f"{result['presented_fps']:.3f} fps, rate {result['playback_rate']:.4f}, "
              f"VO drops +{result['vo_drop_delta']}, decoder drops +{result['decoder_drop_delta']}, "
              f"hwdec {result['hwdec']}, screen {result['screen_max_fps']} Hz", flush=True)
        if result["vo_drop_delta"] != 0:
            failures.append(f"{case['name']}: VO drop count grew by {result['vo_drop_delta']}")
        if result["decoder_drop_delta"] != 0:
            failures.append(f"{case['name']}: decoder drop count grew by {result['decoder_drop_delta']}")
        if abs(result["presented_fps"] / source_fps - 1) > 0.01:
            failures.append(f"{case['name']}: presented {result['presented_fps']:.3f} fps, "
                            f"source {source_fps:.3f} fps ±1%")
        if abs(result["playback_rate"] - 1) > 0.01:
            failures.append(f"{case['name']}: playback clock ran at {result['playback_rate']:.4f}x")
        if not result["swaps_match"]:
            failures.append(f"{case['name']}: {end['swaps']} swaps reported for {end['presented_frames']} frames")


def about_expected(executable, receipt):
    contents = executable.parent.parent
    plist = plistlib.loads((contents / "Info.plist").read_bytes())
    if not (contents / "Resources" / "LICENSE").is_file():
        raise ValueError("The app is missing its bundled license")
    frameworks = contents / "Frameworks"
    libmpv = next(iter(sorted(frameworks.glob("libmpv*.dylib"))), None)
    if libmpv is None:
        raise ValueError("The app is missing its bundled libmpv")
    probe = """
import ctypes as c
import json
import sys

lib = c.CDLL(sys.argv[1])
lib.mpv_create.restype = c.c_void_p
lib.mpv_initialize.argtypes = [c.c_void_p]
lib.mpv_get_property_string.argtypes = [c.c_void_p, c.c_char_p]
lib.mpv_get_property_string.restype = c.c_void_p
lib.mpv_free.argtypes = [c.c_void_p]
lib.mpv_free.restype = None
lib.mpv_terminate_destroy.argtypes = [c.c_void_p]
lib.mpv_terminate_destroy.restype = None
handle = lib.mpv_create()
if not handle:
    raise RuntimeError("Bundled libmpv could not create a probe handle")
try:
    if lib.mpv_initialize(handle) < 0:
        raise RuntimeError("Bundled libmpv could not initialize its probe handle")
    versions = {}
    for name, prop in (("libmpv", b"mpv-version"), ("FFmpeg", b"ffmpeg-version")):
        value = lib.mpv_get_property_string(handle, prop)
        if not value:
            raise RuntimeError(f"Bundled libmpv did not report {prop!r}")
        try:
            versions[name] = c.string_at(value).decode()
        finally:
            lib.mpv_free(value)
finally:
    lib.mpv_terminate_destroy(handle)
appkit = c.CDLL("/System/Library/Frameworks/AppKit.framework/AppKit")
versions["AppKit"] = c.c_double.in_dll(appkit, "NSAppKitVersionNumber").value
print(json.dumps(versions))
"""
    # The separate probe needs a dylib lookup path. The app under test launches without DYLD_*.
    env = {key: value for key, value in os.environ.items() if not key.startswith("DYLD_")}
    versions = json.loads(command(sys.executable, "-c", probe, str(libmpv), capture_output=True, text=True,
                                  env={**env, "DYLD_LIBRARY_PATH": str(frameworks)}).stdout)
    product = command("sw_vers", "-productVersion", capture_output=True, text=True).stdout.strip()
    product_parts = product.split(".")
    return {
        "name": plist["CFBundleName"],
        "App": {
            "Version": receipt["bundle_version"], "Channel": plist["OKPReleaseChannel"],
            "Update channel": "Beta",
            "Build": receipt["bundle_build"], "Revision": receipt["bundle_revision"],
            "License": plist["OKPLicense"],
            **({"Based on": plist["OKPTestBase"], "Repairs": ", ".join(plist["OKPTestRepairs"])}
               if "OKPTestBase" in plist else {}),
        },
        "Engine": {
            "libmpv": versions["libmpv"], "FFmpeg": versions["FFmpeg"],
            "Render API": "libmpv render", "Graphics": "OpenGL · CAOpenGLLayer",
        },
        "Host": {
            "macOS": ".".join(product_parts + ["0"] * (3 - len(product_parts))),
            "AppKit": str(versions["AppKit"]), "CPU": command("uname", "-m", capture_output=True, text=True).stdout.strip(),
            "Install": "Relocated ZIP preview",
        },
    }


def check_about_copy(result, expected):
    failures = result["assertion_failures"]
    lines = result.get("copied_about_diagnostics", "").split("\n\n")
    if len(lines) != 4 or lines[0] != expected["name"]:
        failures.append("about-identity:clipboard_metadata")
        result["status"] = "failed"
        return
    for block, section in zip(lines[1:], ("App", "Engine", "Host"), strict=True):
        title, _, content = block.partition("\n")
        actual = content.splitlines()
        valid = title == section
        if section == "Engine":
            decode_rows = [row for row in actual if row.startswith("  Hardware decode: ")]
            if len(decode_rows) == 1 and decode_rows[0].removeprefix("  Hardware decode: ").strip():
                actual.remove(decode_rows[0])
            else:
                valid = False
        if not valid or sorted(actual) != sorted(f"  {key}: {value}" for key, value in expected[section].items()):
            failures.append(f"about-identity:clipboard_{section.lower()}_metadata")
    if failures:
        result["status"] = "failed"


@contextmanager
def http_fixture(video, enabled):
    if not enabled:
        yield None
        return

    body = video.read_bytes()
    modes_url = video.parent.parent / "modes-url.mp4"
    modes_url_body = modes_url.read_bytes() if modes_url.is_file() else body
    stream_mp4 = video.parent / "stream.mp4"
    stream_mp4_body = stream_mp4.read_bytes() if stream_mp4.is_file() else body
    live_ts = video.parent / "live.ts"
    live_ts_body = live_ts.read_bytes() if live_ts.is_file() else None
    stop_live = Event()
    release = {name: Event() for name in ("release-stall", "release-buffer", "release-stale", "allow-retry")}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            path = self.path.removeprefix("/")
            if path in release:
                release[path].set()
                self.send_response(204)
                self.end_headers()
                return
            if path == "live.ts" and live_ts_body is not None:
                self.send_response(200)
                self.send_header("Content-Type", "video/mp2t")
                self.send_header("Accept-Ranges", "none")
                self.send_header("Connection", "close")
                self.end_headers()
                try:
                    initial = min(len(live_ts_body), max(65536, len(live_ts_body) // 3))
                    self.wfile.write(live_ts_body[:initial])
                    self.wfile.flush()
                    offset = initial
                    chunk = max(4096, (len(live_ts_body) - initial) // 30)
                    deadline = time.monotonic() + 20.0
                    while time.monotonic() < deadline and not stop_live.wait(0.15):
                        if offset >= len(live_ts_body):
                            offset = 0
                        nxt = min(len(live_ts_body), offset + chunk)
                        self.wfile.write(live_ts_body[offset:nxt])
                        self.wfile.flush()
                        offset = nxt
                except (BrokenPipeError, ConnectionResetError, OSError):
                    pass
                return
            if path == "stall.mp4":
                if not release["release-stall"].wait(20):
                    return
            elif path == "stale.mp4":
                release["release-stale"].wait(20)
                self.send_error(404)
                return
            elif path not in {"buffer.mp4", "single.mp4", "modes-url.mp4", "stream.mp4"}:
                if path != "failure.mp4" or not release["allow-retry"].is_set():
                    self.send_error(404)
                    return

            payload = (modes_url_body if path == "modes-url.mp4"
                       else stream_mp4_body if path == "stream.mp4"
                       else body)
            start = 0
            end = len(payload) - 1
            range_header = self.headers.get("Range")
            if range_header:
                first, _, last = range_header.removeprefix("bytes=").partition("-")
                start = int(first) if first else 0
                end = min(int(last), end) if last else end
                if start > end:
                    self.send_error(416)
                    return
                self.send_response(206)
                self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            else:
                self.send_response(200)
            self.send_header("Content-Type", "video/mp4")
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            try:
                if path == "buffer.mp4":
                    # Let mpv open and play an initial portion before the
                    # server stops delivering bytes. Hold all ranges after it.
                    boundary = min(end + 1, max(start, len(payload) // 22))
                    self.wfile.write(payload[start:boundary])
                    if boundary < end + 1 and release["release-buffer"].wait(20):
                        self.wfile.write(payload[boundary:end + 1])
                else:
                    self.wfile.write(payload[start:end + 1])
            except (BrokenPipeError, ConnectionResetError):
                pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/"
        finally:
            stop_live.set()
            for event in release.values():
                event.set()
            server.shutdown()
            thread.join()


# The second part of a test build's number starts here; see generate-macos-info-plist.py.
TEST_BUILD = 1_000_000


@contextmanager
def feedback_fixture(folder, appearance):
    # The core's own tests hold its reports to the same list.
    shared = ROOT / "rust/crates/okp-core/tests/fixtures/feedback_fields.json"
    fields_of_a_report = set(json.loads(shared.read_text())["always"])
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            try:
                assert self.path == "/api/feedback/ok-player"
                assert "Authorization" not in self.headers and "Cookie" not in self.headers
                length = int(self.headers["Content-Length"])
                assert 0 < length < 9 * 1024 * 1024
                data = self.rfile.read(length)
                mime = BytesParser(policy=policy.default).parsebytes(
                    f"Content-Type: {self.headers['Content-Type']}\r\n\r\n".encode() + data
                )
                parts = {part.get_param("name", header="content-disposition"): part.get_payload(decode=True)
                         for part in mime.iter_parts()}
                assert set(parts) == fields_of_a_report | {"screenshot", "log"}
                assert parts["text"].decode() == f"OK Player verifier — {appearance}"
                assert parts["kind"] == b"bug" and UUID(parts["install_id"].decode()).version == 4
                # The service knows a repeated report by it, and takes only random ones.
                assert UUID(parts["report_id"].decode()).version == 4
                meta = json.loads(parts["meta"])
                fields = {"version", "build", "source", "os", "os_version", "arch", "channel"}
                # Every build but one of main is a test build and says what it is made of.
                if int(meta["build"].partition(".")[2]) >= TEST_BUILD:
                    fields.add("test_build")
                    assert meta["test_build"].strip()
                assert set(meta) == fields
                assert meta["os"] == "macOS" and meta["arch"] == "aarch64" and len(meta["source"]) == 40
                assert json.loads(parts["log"])["playback"] == "paused"
                assert parts["screenshot"].startswith(b"\x89PNG\r\n\x1a\n")
                requests.append({
                    "source_sha": meta["source"], "build": meta["build"], "issue_number": 123,
                    "screenshot_sha256": hashlib.sha256(parts["screenshot"]).hexdigest(),
                })
                payload = json.dumps({
                    "issue_number": 123, "issue_url": "https://git.oklabs.uk/BeFeast/ok-player/issues/123",
                }).encode()
            except (AssertionError, KeyError, TypeError, ValueError):
                self.send_error(400)
                return
            self.send_response(201)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/"
        finally:
            server.shutdown()
            thread.join()
            (folder / "feedback-loopback.json").write_text(json.dumps(requests, indent=2))


@contextmanager
def lrclib_fixture(folder):
    requests = []
    requests_lock = Lock()
    slow_gate = Event()
    timeout_gate = Event()

    synced_sheet = "\n".join([
        "[00:00.50]Echoes across the midnight sky",
        "[00:01.80]Silver rails go rushing by",
        "[00:03.20]Headlights paint the quiet lane",
        "[00:04.60]Soft reflections in the rain",
        "[00:06.00]Every signal finds its home",
        "[00:07.20]Far away from all we roam",
        "[00:08.00]",
        "[00:09.10]Static fades into the blue",
        "[00:10.30]Every pulse is ringing true",
        "[00:11.50]Hold the frequency in view",
        "[00:12.60]Waiting for the morning dew",
        "[00:13.50]Midnight echoes fill the room",
        "[00:15.00]Lanterns glowing in the gloom",
        "[00:16.50]Turn the dial and let it play",
        "[00:18.00]Carry shadows far away",
        "[00:20.00]Until the quiet break of day",
    ]) + "\n"

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def send_json(self, status, payload):
            body = json.dumps(payload).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def do_GET(self):
            parsed = urlsplit(self.path)
            if parsed.path in {"/control/release-slow", "/control/hold-slow"}:
                slow_gate.set() if parsed.path.endswith("release-slow") else slow_gate.clear()
                self.send_response(204)
                self.end_headers()
                return

            params = {key: values[0] for key, values in parse_qs(parsed.query).items() if values}
            with requests_lock:
                requests.append({
                    "path": parsed.path,
                    "query": params,
                    "user_agent": self.headers.get("User-Agent", ""),
                })

            track = params.get("track_name", "")
            if parsed.path == "/api/get":
                if track == "Slow Signal":
                    slow_gate.wait(12)
                    self.send_json(200, {
                        "trackName": "Slow Signal",
                        "artistName": "Fixture Band",
                        "albumName": "Lookup Sessions",
                        "duration": 30.0,
                        "instrumental": False,
                        "syncedLyrics": "[00:01.00]Late stale slow track lyrics\n",
                        "plainLyrics": "Late stale slow track lyrics\n",
                    })
                    return
                if track == "Midnight Echo":
                    self.send_json(200, {
                        "trackName": "Midnight Echo",
                        "artistName": "Fixture Band",
                        "albumName": "Lookup Sessions",
                        "duration": 30.0,
                        "instrumental": False,
                        "syncedLyrics": synced_sheet,
                        "plainLyrics": "Echoes across the midnight sky\n",
                    })
                    return
                if track == "Glass Horizon":
                    self.send_json(200, {
                        "trackName": "Glass Horizon",
                        "artistName": "Fixture Band",
                        "albumName": "Lookup Sessions",
                        "duration": 30.0,
                        "instrumental": True,
                        "syncedLyrics": None,
                        "plainLyrics": None,
                    })
                    return
                if track == "Stalled Relay":
                    timeout_gate.wait(6)
                    self.send_json(504, {"code": 504, "name": "GatewayTimeout"})
                    return
                self.send_json(404, {"code": 404, "name": "TrackNotFound"})
                return

            if parsed.path == "/api/search":
                if track == "Harbor Drift":
                    self.send_json(200, [
                        {
                            "trackName": "Other Song",
                            "artistName": "Different Band",
                            "duration": 210.0,
                            "instrumental": False,
                            "plainLyrics": "Unrelated track",
                        },
                        {
                            "trackName": "Harbor Drift",
                            "artistName": "Fixture Band",
                            "duration": 30.0,
                            "instrumental": False,
                            "syncedLyrics": None,
                            "plainLyrics": (
                                "Fog lifts softly from the pier\n"
                                "Lanterns glow along the quay\n"
                                "Every tide is drawing near\n"
                                "Carrying the night away\n"
                            ),
                        },
                    ])
                    return
                self.send_json(200, [])
                return

            self.send_json(404, {"code": 404, "name": "NotFound"})

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            slow_gate.set()
            timeout_gate.set()
            server.shutdown()
            thread.join()
            with requests_lock:
                (folder / "lrclib-loopback.json").write_text(json.dumps(requests, indent=2) + "\n")


@contextmanager
def open_url_fixture(video, folder, with_yt_dlp):
    body = video.read_bytes()
    video_only_path = video.with_name("open-preview-video.mp4")
    audio_only_path = video.with_name("open-preview-audio.m4a")
    video_only = video_only_path.read_bytes() if video_only_path.is_file() else body
    audio_only = audio_only_path.read_bytes() if audio_only_path.is_file() else b""
    allow_retry = Event()
    release_stale = Event()
    requests_log = []
    requests_lock = Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def serve_bytes(self, payload, content_type):
            start = 0
            end = len(payload) - 1
            range_header = self.headers.get("Range")
            if range_header:
                first, _, last = range_header.removeprefix("bytes=").partition("-")
                start = int(first) if first else 0
                end = min(int(last), end) if last else end
                if start > end or start < 0:
                    self.send_error(416)
                    return
                self.send_response(206)
                self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            else:
                self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            try:
                self.wfile.write(payload[start:end + 1])
            except (BrokenPipeError, ConnectionResetError):
                pass

        def do_GET(self):
            path = urlsplit(self.path).path.removeprefix("/")
            with requests_lock:
                requests_log.append(path)
            if path == "control/allow-retry":
                allow_retry.set()
                self.send_response(204)
                self.end_headers()
                return
            if path == "control/release-stale":
                release_stale.set()
                self.send_response(204)
                self.end_headers()
                return
            if path == "control/wait-stale":
                release_stale.wait(12)
                self.send_response(204)
                self.end_headers()
                return
            if path == "flaky.mp4":
                if not allow_retry.is_set():
                    self.send_error(404)
                    return
                self.serve_bytes(body, "video/mp4")
                return
            if path in {"direct.mp4", "pasted.mp4", "dropped.mp4", "yt-muxed.mp4", "yt-live.mp4", "yt-stale.mp4"}:
                self.serve_bytes(body, "video/mp4")
                return
            if path == "yt-video.mp4":
                self.serve_bytes(video_only, "video/mp4")
                return
            if path == "yt-audio.m4a" and audio_only:
                self.serve_bytes(audio_only, "audio/mp4")
                return
            self.send_error(404)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        base = f"http://127.0.0.1:{server.server_port}/"
        yt_dlp_path = None
        if with_yt_dlp:
            yt_dlp_path = folder / "fake-yt-dlp"
            yt_dlp_path.write_text(
                f"""#!/usr/bin/env python3
import json, sys, urllib.request

base = {base!r}
url = sys.argv[-1]
if "v=okmuxed" in url:
    print(json.dumps({{
        "title": "Loopback YouTube Fixture",
        "duration": 18,
        "is_live": False,
        "url": base + "yt-muxed.mp4",
    }}))
elif "v=okdash" in url:
    print(json.dumps({{
        "title": "Loopback DASH Fixture",
        "duration": 18,
        "is_live": False,
        "requested_formats": [
            {{"url": base + "yt-video.mp4", "vcodec": "avc1", "acodec": "none", "http_headers": {{"User-Agent": "OKPlayerVerify/1.0"}}}},
            {{"url": base + "yt-audio.m4a", "vcodec": "none", "acodec": "mp4a"}},
        ],
    }}))
elif "v=oklive" in url:
    print(json.dumps({{
        "title": "Loopback Live Stream",
        "is_live": True,
        "url": base + "yt-live.mp4",
    }}))
elif "v=okprivate" in url:
    print(json.dumps({{
        "title": "Loopback Private Fixture",
        "duration": 18,
        "is_live": False,
        "url": base + "yt-muxed.mp4",
    }}))
elif "v=slowstale" in url:
    try:
        urllib.request.urlopen(base + "control/wait-stale", timeout=15).read()
    except Exception:
        pass
    print(json.dumps({{
        "title": "Late Stale Video",
        "duration": 18,
        "is_live": False,
        "url": base + "yt-stale.mp4",
    }}))
elif "v=outdated" in url:
    sys.stderr.write("ERROR: Unable to extract uploader id; please report this issue\\n")
    raise SystemExit(1)
else:
    sys.stderr.write("ERROR: Unsupported fixture URL: " + url + "\\n")
    raise SystemExit(1)
""",
                encoding="utf-8",
            )
            yt_dlp_path.chmod(0o755)
        try:
            yield (base, yt_dlp_path)
        finally:
            allow_retry.set()
            release_stale.set()
            server.shutdown()
            thread.join()
            with requests_lock:
                (folder / "open-url-loopback.json").write_text(json.dumps(requests_log, indent=2) + "\n")


@contextmanager
def replay_cache_fixture(video, folder, seconds):
    body = video.read_bytes()
    counts = {}
    counts_lock = Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def serve_bytes(self, payload, content_type):
            start = 0
            end = len(payload) - 1
            range_header = self.headers.get("Range")
            if range_header:
                first, _, last = range_header.removeprefix("bytes=").partition("-")
                start = int(first) if first else 0
                end = min(int(last), end) if last else end
                if start > end or start < 0:
                    self.send_error(416)
                    return
                self.send_response(206)
                self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            else:
                self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            try:
                self.wfile.write(payload[start:end + 1])
            except (BrokenPipeError, ConnectionResetError):
                pass

        def do_GET(self):
            path = urlsplit(self.path).path.removeprefix("/")
            if path == "stats.json":
                with counts_lock:
                    snapshot = {"clip_size": len(body), "counts": dict(counts)}
                payload = json.dumps(snapshot).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
                return
            with counts_lock:
                counts[path] = counts.get(path, 0) + 1
            if path in {"clip-a.mp4", "clip-b.mp4", "clip-c.mp4"}:
                self.serve_bytes(body, "video/mp4")
                return
            if path == "live.m3u8":
                self.serve_bytes(b"#EXTM3U\n", "application/vnd.apple.mpegurl")
                return
            self.send_error(404)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        # The replay cache saves through yt-dlp (as on Linux): this stand-in answers the
        # VOD probe and fetches the clip from the loopback server, so every save counts.
        yt_dlp_path = folder / "fake-yt-dlp-replay"
        yt_dlp_path.write_text(
            """#!/usr/bin/env python3
import json, os, sys, urllib.request

args = sys.argv[1:]
url = args[-1]
if "--dump-single-json" in args:
    print(json.dumps({"_type": "video", "title": "Loopback Replay Fixture", "duration": CLIP_SECONDS,
                      "is_live": False, "url": url}))
    raise SystemExit(0)
staging = args[args.index("--paths") + 1]
out = os.path.join(staging, "media.mp4")
with urllib.request.urlopen(url, timeout=20) as response, open(out, "wb") as handle:
    body = response.read()
    handle.write(body)
print("OKP-PROGRESS\\t%d\\t%d\\t%d" % (len(body), len(body), len(body)), flush=True)
print("OKP-OUTPUT\\t" + json.dumps(out), flush=True)
""".replace("CLIP_SECONDS", str(seconds)),
            encoding="utf-8",
        )
        yt_dlp_path.chmod(0o755)
        try:
            yield (f"http://127.0.0.1:{server.server_port}", yt_dlp_path)
        finally:
            server.shutdown()
            thread.join()
            with counts_lock:
                (folder / "replay-cache-loopback.json").write_text(
                    json.dumps({"clip_size": len(body), "counts": counts}, indent=2) + "\n"
                )


@contextmanager
def save_video_fixture(video, folder):
    body = video.read_bytes()
    mkv_path = video.with_name("save-video-fixture.mkv")
    release_cancel = Event()
    requests_log = []
    requests_lock = Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def serve_bytes(self, payload, content_type):
            start = 0
            end = len(payload) - 1
            range_header = self.headers.get("Range")
            if range_header:
                first, _, last = range_header.removeprefix("bytes=").partition("-")
                start = int(first) if first else 0
                end = min(int(last), end) if last else end
                if start > end or start < 0:
                    self.send_error(416)
                    return
                self.send_response(206)
                self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            else:
                self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            try:
                self.wfile.write(payload[start:end + 1])
            except (BrokenPipeError, ConnectionResetError):
                pass

        def do_GET(self):
            path = urlsplit(self.path).path.removeprefix("/")
            with requests_lock:
                requests_log.append(path)
            if path == "control/wait-cancel":
                release_cancel.wait(20)
                self.send_response(204)
                self.end_headers()
                return
            if path in {"play-cancel.mp4", "play-fail.mp4", "play-ok.mp4", "play-private.mp4"}:
                self.serve_bytes(body, "video/mp4")
                return
            self.send_error(404)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        base = f"http://127.0.0.1:{server.server_port}/"
        yt_dlp_path = folder / "fake-yt-dlp-save"
        yt_dlp_path.write_text(
            f"""#!/usr/bin/env python3
import json, os, shutil, signal, sys, time, urllib.request

BASE = {base!r}
MKV_PATH = {str(mkv_path)!r}
args = sys.argv[1:]
url = args[-1]

def title_for(target):
    if "v=oksavecancel" in target:
        return "Loopback Cancel Fixture"
    if "v=oksavefail" in target:
        return "Loopback Fail Fixture"
    if "v=oksaveprivate" in target:
        return "Loopback Private Save Fixture"
    return "Loopback Save Fixture"

if ("--dump-single-json" in args and "--skip-download" in args) or "-J" in args:
    if "v=oksavecancel" in url:
        stream = BASE + "play-cancel.mp4"
    elif "v=oksavefail" in url:
        stream = BASE + "play-fail.mp4"
    elif "v=oksaveprivate" in url:
        stream = BASE + "play-private.mp4"
    else:
        stream = BASE + "play-ok.mp4"
    print(json.dumps({{
        "_type": "video",
        "title": title_for(url),
        "duration": 18,
        "is_live": False,
        "url": stream,
    }}))
    raise SystemExit(0)

staging = args[args.index("--paths") + 1]
if "v=oksavecancel" in url:
    with open(os.path.join(staging, "media.mkv.part"), "wb") as handle:
        handle.write(b"owned-cancel-partial")
    print("OKP-PROGRESS\\t45000\\t100000\\t100000", flush=True)
    def on_term(_sig, _frame):
        raise SystemExit(143)
    signal.signal(signal.SIGTERM, on_term)
    try:
        urllib.request.urlopen(BASE + "control/wait-cancel", timeout=22).read()
    except Exception:
        pass
    raise SystemExit(143)

if "v=oksavefail" in url:
    with open(os.path.join(staging, "media.mkv.part"), "wb") as handle:
        handle.write(b"owned-fail-partial")
    print("OKP-PROGRESS\\t20000\\t100000\\t100000", flush=True)
    sys.stderr.write("ERROR: deterministic save download failure\\n")
    raise SystemExit(1)

print("OKP-PROGRESS\\t35000\\t100000\\t100000", flush=True)
time.sleep(0.05)
print("OKP-PROGRESS\\t75000\\t100000\\t100000", flush=True)
out = os.path.join(staging, "media.mkv")
with open(os.path.join(staging, "media.f140.m4a"), "wb") as handle:
    handle.write(b"temp-intermediate")
shutil.copyfile(MKV_PATH, out)
print("OKP-PROGRESS\\t100000\\t100000\\t100000", flush=True)
print("OKP-OUTPUT\\t" + json.dumps(out), flush=True)
""",
            encoding="utf-8",
        )
        yt_dlp_path.chmod(0o755)
        try:
            yield (base, yt_dlp_path)
        finally:
            release_cancel.set()
            server.shutdown()
            thread.join()
            with requests_lock:
                (folder / "save-video-loopback.json").write_text(json.dumps(requests_log, indent=2) + "\n")


def verify_history_checkpoints(scenario, checkpoints):
    """Validate the visible rows independently of the app's own verdict."""
    for checkpoint in checkpoints:
        name = checkpoint["name"]
        rows = checkpoint.get("rows")
        if (scenario == "welcome-private-and-drop"
                or (scenario == HISTORY_RETENTION and name == "private-history")):
            if checkpoint.get("private_session") is not True or rows != []:
                raise ValueError(f"{name} exposed earlier activity or lost Private Session")
        elif scenario == "welcome-resume-shelf" and name == "shelf":
            if (checkpoint.get("surface") != "continue-watching"
                    or [row["title"] for row in rows] != ["Episode 3", "Dark fallback", "Finished"]
                    or [row.get("state") for row in rows] != ["progress", "progress", "finished"]
                    or any(row.get("available") is not True for row in rows)):
                raise ValueError("Home must show the three newest available fixtures in viewing order")
        elif scenario == "history-page" and name == "history":
            if (checkpoint.get("surface") != "history"
                    or [row["title"] for row in rows] != ["Episode 3", "Dark fallback", "Finished", "Missing episode"]
                    or rows[2].get("state") != "finished" or rows[3].get("available") is not False):
                raise ValueError("History dropped or reordered a finished or unavailable item")


def run_process(executable, scenario, video, profile, output, folder, appearance, negative_control, phase=None,
                extra_env=None, ffmpeg=None):
    env = {key: value for key, value in os.environ.items() if not key.startswith("DYLD_")}
    env.update({
        "TZ": "UTC",
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        "OKP_PICTURES_DIR": str(profile / "pictures"),
    })
    if scenario.stem == "capture-clean-and-subtitled":
        env["OKP_SCREENSHOT_TIMESTAMP_MS"] = "1700000000000"
    env.update(extra_env or {})
    if scenario.stem == "karaoke-stems" and ffmpeg:
        # Hosted runners provide a versioned binary outside PATH. Exercise the
        # regular executable discovery with that same pinned fixture encoder.
        tools = profile / "encoder"
        tools.mkdir()
        (tools / "ffmpeg").symlink_to(Path(ffmpeg).resolve())
        env["PATH"] = str(tools) + os.pathsep + env.get("PATH", os.defpath)
    argv = [executable, f"--verify-scenario={scenario}", f"--verify-fixture={video}",
            f"--verify-output={folder}", f"--verify-profile={profile}",
            f"--verify-appearance={appearance}"]
    if negative_control:
        argv.append("--verify-negative-control")
    if phase:
        argv.append(f"--verify-phase={phase}")
    if scenario.stem == "capture-export-clip":
        if ffmpeg:
            argv.append(f"--verify-ffmpeg={Path(ffmpeg).resolve()}")
        profile.mkdir(parents=True, exist_ok=True)
        slow_script = profile / "slow-ffmpeg"
        slow_script.write_text(
            "#!/bin/sh\n"
            "trap 'exit 143' TERM INT\n"
            "for arg in \"$@\"; do last=\"$arg\"; done\n"
            "printf 'PARTIAL_BYTES' > \"$last\"\n"
            "echo 'out_time_us=1000000'\n"
            "echo 'progress=continue'\n"
            "sleep 20\n",
            encoding="utf-8",
        )
        slow_script.chmod(0o755)
        fail_script = profile / "fail-ffmpeg"
        fail_script.write_text(
            "#!/bin/sh\n"
            "for arg in \"$@\"; do last=\"$arg\"; done\n"
            "printf 'BROKEN_PARTIAL' > \"$last\"\n"
            "echo 'Simulated encoder failure: codec initialization failed' >&2\n"
            "exit 1\n",
            encoding="utf-8",
        )
        fail_script.chmod(0o755)
        argv.append(f"--verify-slow-ffmpeg={slow_script}")
        argv.append(f"--verify-fail-ffmpeg={fail_script}")
    is_open_url = scenario.stem in {"open-direct-url", "open-youtube"}
    is_replay_cache = scenario.stem in {"settings-integration", "integration-replay-cache"}
    is_save_video = scenario.stem == "save-online-video"
    fixture_server = (feedback_fixture(folder, appearance) if scenario.stem == "feedback-dialog"
                      else lrclib_fixture(folder) if scenario.stem == "lyrics-lookup"
                      else karaoke_fixture(video, folder, live=scenario.stem == "karaoke-live-progress")
                      if scenario.stem in {"karaoke-stems", "karaoke-service-settings", "karaoke-vocal-blend",
                                           "karaoke-live-progress", "karaoke-history"}
                      else open_url_fixture(video, folder, scenario.stem == "open-youtube") if is_open_url
                      else save_video_fixture(video, folder) if is_save_video
                      else replay_cache_fixture(video, folder, REPLAY_CLIP_SECONDS[scenario.stem]) if is_replay_cache
                      else http_fixture(video, scenario.stem in {"osc-status", "queue-single", "queue-modes-m3u",
                                                                 "chapter-thumbnails", "osc-seek-and-ab",
                                                                 "capture-export-clip"}))
    with fixture_server as fixture_info, (folder / "app.log").open("w") as log:
        if is_open_url or is_save_video or is_replay_cache:
            url, yt_dlp_path = fixture_info
            argv.append(f"--verify-http-fixture={url}")
            if yt_dlp_path:
                argv.append(f"--verify-yt-dlp={yt_dlp_path}")
        elif fixture_info:
            argv.append(f"--verify-http-fixture={fixture_info}")
        try:
            run = subprocess.run(
                argv,
                stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, env=env, timeout=105,
            )
        except subprocess.TimeoutExpired:
            return {"appearance": appearance, "status": "error", "error": "App verifier timed out"}
    try:
        result = json.loads((folder / "app-result.json").read_text())
    except (OSError, ValueError):
        return {"appearance": appearance, "status": "error",
                "error": f"App produced no readable verdict (exit {run.returncode})"}
    result["exit_code"] = run.returncode
    status = result.get("status")
    if (run.returncode, status) in {(0, "passed"), (1, "failed")}:
        expected = [step["name"] for step in read_scenario(scenario)["steps"]
                    if step["action"] in {"capture", "check_update"} and step.get("phase") == phase]
        if [point["name"] for point in result["checkpoints"]] != expected:
            return {**result, "status": "error", "error": "App did not return every checkpoint"}
        if scenario.stem in HISTORY_CONTROLS and not negative_control:
            try:
                verify_history_checkpoints(scenario.stem, result["checkpoints"])
            except (ValueError, KeyError, TypeError) as error:
                return {**result, "status": "error", "error": str(error)}
        if scenario.stem == "feedback-dialog":
            requests = json.loads((folder / "feedback-loopback.json").read_text())
            if (len(requests) != 1 or requests[0]["source_sha"] != result.get("source_sha")
                    or requests[0]["screenshot_sha256"] != digest(folder / "attached-player.png")):
                return {**result, "status": "error", "error": "Feedback did not deliver the attached PNG exactly once"}
            result["feedback_loopback"] = requests[0]
        if scenario.stem == "lyrics-lookup":
            requests = json.loads((folder / "lrclib-loopback.json").read_text())
            if not requests or not all(req["user_agent"].startswith("OK Player/") for req in requests):
                return {**result, "status": "error", "error": "LRCLIB requests lacked the required OK Player User-Agent"}
            def count(path, track):
                return sum(1 for req in requests if req["path"] == path and req["query"].get("track_name") == track)
            # Cancelled, cancelled by the next track, cancelled by Private Session, and asked again after it.
            # Without Cancel the first of them is still in flight at the next track.
            if (count("/api/get", "Slow Signal") != (3 if negative_control else 4)
                    or count("/api/search", "Slow Signal") != 0
                    or count("/api/get", "Midnight Echo") != 1
                    or count("/api/search", "Midnight Echo") != 0
                    or count("/api/get", "Harbor Drift") != 1
                    or count("/api/search", "Harbor Drift") != 1
                    or count("/api/get", "Glass Horizon") != 1
                    or count("/api/search", "Glass Horizon") != 0
                    or count("/api/get", "Lost Transmission") != 1
                    or count("/api/search", "Lost Transmission") != 1
                    or count("/api/get", "Stalled Relay") != 1):
                return {**result, "status": "error",
                        "error": f"LRCLIB loopback request counts violated cache/sidecar/privacy contract: {requests}"}
            result["lrclib_loopback"] = {
                "request_count": len(requests),
                "midnight_echo_get_count": count("/api/get", "Midnight Echo"),
                "lost_transmission_get_count": count("/api/get", "Lost Transmission"),
            }
        if scenario.stem == "karaoke-stems" and not negative_control:
            requests = json.loads((folder / "karaoke-loopback.json").read_text())
            uploads = [req for req in requests if req["kind"] == "upload"]
            titles = [req["title"] for req in uploads]
            cancels = [req["job"] for req in requests if req["kind"] == "cancel"]
            if (titles != ["Karaoke Fixture", "Karaoke Fixture", "Broken Fixture"] or cancels != [1]
                    or not all(req["compact_audio"] for req in uploads[:2])
                    or not all(req["has_file"] and not req["chunked"] for req in uploads)
                    or not all(req["user_agent"] == "OK Player karaoke" for req in requests)
                    or not all(req["authorization"] == "Bearer verify-token" for req in requests)):
                return {**result, "status": "error",
                        "error": f"Karaoke loopback requests violated the job/cancel/cache contract: {requests}"}
            result["karaoke_loopback"] = {"uploads": titles, "cancelled_jobs": cancels,
                                          "request_count": len(requests)}
        if scenario.stem == "karaoke-live-progress" and not negative_control:
            requests = json.loads((folder / "karaoke-loopback.json").read_text())
            uploads = [req["title"] for req in requests if req["kind"] == "upload"]
            polls = {job: sum(1 for req in requests if req["kind"] == "status" and req["job"] == job)
                     for job in (1, 2, 3)}
            sockets = {job: sum(1 for req in requests if req["kind"] == "ws" and req["job"] == job)
                       for job in (1, 2, 3)}
            cancels = [req["job"] for req in requests if req["kind"] == "cancel"]
            drops = [req["job"] for req in requests if req["kind"] == "ws_drop"]
            if (uploads != ["Karaoke Fixture", "Karaoke Fixture", "Drop Fixture"] or cancels != [1]
                    or polls[1] != 0 or polls[2] != 0 or polls[3] < 1
                    or not all(sockets[job] >= 1 for job in (1, 2, 3)) or drops != [3]
                    or any(req["kind"] == "ws_refused" for req in requests)
                    or not all(req["authorization"] == "Bearer verify-token"
                               and req["user_agent"] == "OK Player karaoke" for req in requests)):
                return {**result, "status": "error",
                        "error": f"Karaoke live progress violated the socket/poll/cancel contract: {requests}"}
            result["karaoke_live_loopback"] = {"uploads": uploads, "status_polls": polls,
                                               "progress_sockets": sockets, "cancelled_jobs": cancels,
                                               "dropped_sockets": drops}
        if scenario.stem == "karaoke-vocal-blend" and not negative_control:
            requests = json.loads((folder / "karaoke-loopback.json").read_text())
            titles = [req["title"] for req in requests if req["kind"] == "upload"]
            stems = sorted((req["job"], req["name"]) for req in requests if req["kind"] == "artifact")
            if (titles != ["Karaoke Fixture", "No Vocals Fixture"]
                    or (1, "vocals.mp3") not in stems or (2, "vocals.mp3") not in stems):
                return {**result, "status": "error",
                        "error": f"Vocal blend loopback requests violated the two-job/vocals contract: {requests}"}
            result["karaoke_blend_loopback"] = {"uploads": titles, "artifacts": stems}
        if scenario.stem == "karaoke-history" and not negative_control:
            requests = json.loads((folder / "karaoke-loopback.json").read_text())
            titles = [req["title"] for req in requests if req["kind"] == "upload"]
            if titles != ["Karaoke Fixture"]:
                return {**result, "status": "error",
                        "error": f"Open in Karaoke must never start a new upload: {requests}"}
            result["karaoke_history_loopback"] = {"uploads": titles, "request_count": len(requests)}
        if scenario.stem == "karaoke-service-settings" and not negative_control:
            requests = json.loads((folder / "karaoke-loopback.json").read_text())
            identity = [(req["status"], req["authorization"]) for req in requests if req["kind"] == "me"]
            expected = [(401, ""), (200, f"Bearer {KARAOKE_SERVICE_TOKEN}")]
            if identity != expected or any(req["kind"] != "me" for req in requests) or any(
                    req["user_agent"] != "OK Player karaoke" for req in requests):
                return {**result, "status": "error",
                        "error": f"Karaoke service test violated the /me-only contract: {requests}"}
            result["karaoke_service_loopback"] = {"identity_requests": [status for status, _ in identity]}
        if scenario.stem == "open-youtube":
            requests = json.loads((folder / "open-url-loopback.json").read_text())
            if "yt-stale.mp4" in requests:
                return {**result, "status": "error", "error": "Stale yt-dlp stream yt-stale.mp4 was fetched"}
            result["open_url_loopback"] = {"request_count": len(requests)}
        for checkpoint in result["checkpoints"]:
            path = folder / checkpoint["png"]
            checkpoint["png"] = path.relative_to(output).as_posix()
            checkpoint["png_sha256"] = digest(path)
    elif result.get("status") not in {"blocked_environment", "error"}:
        result.update(status="error", error="App status and exit code disagree")
    return result


def profile_digest(profile):
    """The files of the app's profile, without the installation and the report beside them."""
    return {str(path.relative_to(profile)): digest(path) for name in ("data", "config", "cache")
            for path in sorted((profile / name).rglob("*")) if path.is_file()}


def running_from(app):
    """Whether any process executes a file of this bundle."""
    try:
        listing = subprocess.run(["/usr/sbin/lsof", "-w", "-t", "--", str(app / "Contents/MacOS/ok-player")],
                                 capture_output=True, text=True, check=False, timeout=30)
    except subprocess.TimeoutExpired:
        raise ValueError("lsof did not tell in time who runs the app") from None
    # Nobody has it open: status 1 and not a word. Anything else without a PID is no answer.
    if not listing.stdout.split() and (listing.returncode != 1 or listing.stderr.strip()):
        raise ValueError(f"lsof could not tell who runs the app: {listing.stderr.strip() or listing.returncode}")
    return bool(listing.stdout.split())


def start_until_it_ends(app, environment, seconds=60):
    """Open the app as Launch Services would, without a scenario. Returns its PID and exit status."""
    with subprocess.Popen([str(app / "Contents/MacOS/ok-player")], env={**os.environ, **environment},
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            return process.pid, process.wait(timeout=seconds)
        except subprocess.TimeoutExpired:
            process.kill()
            raise ValueError("The app did not end by itself after an update at a quit") from None


@contextmanager
def update_signing_identity(work, use_hosted=True):
    script = ROOT / "scripts/macos-signing-identity.sh"
    if use_hosted and os.environ.get("OKP_SIGNING_MODE") == "self-signed":
        yield os.environ.copy()
        return
    config = work / "test-signing.cnf"
    config.write_text("""[req]
distinguished_name = dn
x509_extensions = extension
prompt = no
[dn]
CN = OK Player updater verification
[extension]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
subjectKeyIdentifier = hash
""")
    cert = work / "cert.pem"
    secret = work / "key.pem"
    identity = work / "identity.p12"
    password = os.urandom(20).hex()
    command("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-config", config, "-keyout", secret, "-out", cert, capture_output=True)
    command("openssl", "pkcs12", "-export", "-inkey", secret, "-in", cert, "-out", identity,
            "-passout", f"pass:{password}", "-keypbe", "PBE-SHA1-3DES",
            "-certpbe", "PBE-SHA1-3DES", "-macalg", "sha1", capture_output=True)
    import base64
    result = command("bash", script, "import", work / "signing", capture_output=True, text=True,
                     env={**os.environ,
                          "OKP_MACOS_SIGNING_P12_BASE64": base64.b64encode(identity.read_bytes()).decode(),
                          "OKP_MACOS_SIGNING_P12_PASSWORD": password})
    exported = dict(line.split("=", 1) for line in result.stdout.splitlines() if line.startswith("OKP_"))
    try:
        yield {**os.environ, **exported}
    finally:
        command("bash", script, "cleanup", exported["OKP_CODESIGN_KEYCHAIN"])


def run_update_appearance(executable, scenario, video, profile, output, folder, appearance, negative_control,
                          control="update"):
    work = profile / "update"
    work.mkdir(mode=0o700)
    app = work / "OK Player.app"
    manual = control == "manual"
    command("ditto", executable.parents[2], app)
    metadata = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    prior = metadata["CFBundleVersion"]
    first, second = map(int, prior.split("."))
    build = f"{first}.{second + 1}"
    source = metadata["OKPSourceSHA"]

    def sign_bundle(copy, env):
        binaries = sorted((copy / "Contents/MacOS").iterdir()) + sorted((copy / "Contents/Frameworks").glob("*.dylib"))
        command("bash", ROOT / "scripts/macos-signing-identity.sh", "sign", *binaries, copy, env=env, timeout=120)
        command("codesign", "--verify", "--deep", "--strict", copy)

    if not manual:
        candidate = work / "next" / app.name
        candidate.parent.mkdir(mode=0o700)
        command("ditto", executable.parents[2], candidate)
        info = candidate / "Contents/Info.plist"
        info.write_bytes(plistlib.dumps({**metadata, "CFBundleVersion": build}))
        with update_signing_identity(work) as env:
            sign_bundle(app, env)
            if control == "wrong-certificate":
                other = work / "identity"
                other.mkdir(mode=0o700)
                with update_signing_identity(other, use_hosted=False) as other_env:
                    sign_bundle(candidate, other_env)
            else:
                sign_bundle(candidate, env)
    quarantine = "0081;00000000;OKPlayerVerification;"
    if not negative_control and control == "update":
        command("xattr", "-w", "com.apple.quarantine", quarantine, app)

    feed = work / "feed"
    latest = feed / "ok-player/macos/beta/latest.json"
    latest.parent.mkdir(parents=True)
    key = f"ok-player/macos/builds/{build}/{ARCHIVE}"
    package = feed / key
    package.parent.mkdir(parents=True)
    if manual:
        # This scenario intercepts the URL at the AppKit handoff and must never
        # fetch a payload. The install scenario exercises a real signed ZIP.
        package.write_bytes(bytes(1024))
    else:
        command("ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", candidate, package, timeout=120)
    content = {"source": source, "build": build, "version": metadata["CFBundleShortVersionString"],
               "filename": ARCHIVE, "sha256": digest(package), "size": package.stat().st_size}
    provenance = package.with_name("provenance.json")
    provenance.write_text(json.dumps(content, sort_keys=True, separators=(",", ":")) + "\n")
    pubkey = work / "fixture.asc"
    # Darwin's Unix socket path must also fit gpg-agent's socket suffixes.
    # Keep the GnuPG home outside the deeper per-appearance fixture directory.
    with tempfile.TemporaryDirectory(prefix="okp-gpg-") as gnupg:
        gpg = ("gpg", "--homedir", gnupg, "--batch", "--pinentry-mode", "loopback", "--passphrase", "")
        try:
            command(*gpg, "--quick-generate-key", "OK Player fixture <test@example.invalid>", "ed25519", "sign", "1d")
            fingerprints = command(*gpg, "--with-colons", "--fingerprint", capture_output=True, text=True).stdout
            fingerprint = next(line.split(":")[9] for line in fingerprints.splitlines() if line.startswith("fpr:"))
            command(*gpg, "--armor", "--output", pubkey, "--export", fingerprint)

            def sign_manifest(path, channel, fields, asset_key, asset_provenance):
                release = {**fields, "schema": 1, "platform": "macos-arm64", "channel": channel,
                           "key": asset_key, "fingerprint": fingerprint,
                           "provenance_sha256": digest(asset_provenance)}
                path.write_text(json.dumps(release, sort_keys=True, separators=(",", ":")) + "\n")
                signature = path.parent / "manifests" / (digest(path) + ".sig")
                signature.parent.mkdir(parents=True, exist_ok=True)
                command(*gpg, "--output", signature, "--detach-sign", path)
                return signature

            manifest_sig = sign_manifest(latest, "beta", content, key, provenance)
            if control == "withdrawn":
                # The same channel later pointing back at the running build: signed
                # now, swapped in after the app has staged the update.
                withdrawn = latest.with_name("withdrawn.json")
                sign_manifest(withdrawn, "beta", {**content, "build": prior},
                              f"ok-player/macos/builds/{prior}/{ARCHIVE}", provenance)
            if manual:
                stable = feed / "ok-player/macos/stable/latest.json"
                stable.parent.mkdir()
                current_key = f"ok-player/macos/builds/{prior}/{ARCHIVE}"
                current_package = feed / current_key
                current_package.parent.mkdir()
                current_package.write_bytes(package.read_bytes())
                current_content = {**content, "build": prior}
                current_provenance = current_package.with_name("provenance.json")
                current_provenance.write_text(json.dumps(current_content, sort_keys=True, separators=(",", ":")) + "\n")
                sign_manifest(stable, "stable", current_content, current_key, current_provenance)
            else:
                command(*gpg, "--output", package.with_suffix(".zip.sig"), "--detach-sign", package, timeout=120)
        finally:
            subprocess.run(["gpgconf", "--homedir", gnupg, "--kill", "all"], check=False)

    if negative_control and not manual:
        corrupt = bytearray(manifest_sig.read_bytes())
        corrupt[-1] ^= 1
        manifest_sig.write_bytes(corrupt)

    requests = []
    current_released, offline = Event(), Event()

    class Handler(SimpleHTTPRequestHandler):
        # The updater reuses connections for the manifest and its detached
        # signature. Serve both on a correctly framed persistent connection.
        protocol_version = "HTTP/1.1"

        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=feed, **kwargs)

        def log_message(self, *_):
            pass

        def do_GET(self):
            requests.append(self.path)
            if control == "withdrawn" and self.path == "/fixture/withdraw":
                latest.write_bytes(latest.with_name("withdrawn.json").read_bytes())
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            if manual:
                if self.path in {"/fixture/release-current", "/fixture/offline"}:
                    (current_released if self.path.endswith("release-current") else offline).set()
                    self.send_response(200)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if self.path == "/ok-player/macos/stable/latest.json" and not current_released.wait(timeout=20):
                    self.send_error(503)
                    return
                if offline.is_set():
                    self.close_connection = True
                    return
            super().do_GET()

    installed_tree = tree_digest(app)
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            result = run_process(app / "Contents/MacOS/ok-player", scenario, video, profile, output, folder,
                                 appearance, negative_control, extra_env={
                                     "OKP_VERIFY_UPDATE_PORT": str(server.server_port),
                                     "OKP_VERIFY_UPDATE_KEY": str(pubkey),
                                     "OKP_VERIFY_UPDATE_RESTART_PROFILE": str(profile),
                                     "OKP_VERIFY_UPDATE_FAIL_STARTUP": str(int(control == "rollback")),
                                     "OKP_VERIFY_UPDATE_WRONG_CERTIFICATE": str(int(control == "wrong-certificate")),
                                     "OKP_VERIFY_UPDATE_CONTROL": control,
                                 })
            if (control == "crash-before-restart" and result.get("exit_code") == -signal.SIGKILL
                    and result.get("left_before_restart") == control
                    and result.get("error") == "App status and exit code disagree"):
                # The verdict was written just before the app killed itself on purpose.
                result.pop("error")
                result["status"] = "passed"
            (folder / "requests.json").write_text(json.dumps(requests, indent=2) + "\n")
            if manual and result["status"] in {"passed", "failed"}:
                observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                if (observed["CFBundleVersion"] != prior
                        or not current_released.is_set() or not offline.is_set()
                        or "/ok-player/macos/stable/latest.json" not in requests
                        or requests.count("/ok-player/macos/beta/latest.json") < 3
                        or any(path.startswith("/ok-player/macos/builds/") for path in requests)):
                    raise ValueError("The manual ZIP scenario did not exercise both feeds without fetching a payload")
                result.update(old_build=prior, offered_build=build, manifest_sha256=digest(latest),
                              manifest_signature_sha256=digest(manifest_sig))
                return result
            if result["status"] != "passed":
                return result
            result.update(old_build=prior, offered_build=build, offered_zip_sha256=content["sha256"],
                          manifest_sha256=digest(latest), manifest_signature_sha256=digest(manifest_sig))
            restarted = profile / "restarted.json"
            if negative_control:
                observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                if (observed["CFBundleVersion"] != prior or restarted.exists()
                        or any(path.startswith("/ok-player/macos/builds/") for path in requests)):
                    raise ValueError("Bad manifest reached download or changed the installed app")
                result["refused_before_download"] = True
            elif control == UPDATE_AT_QUIT:
                # The app has gone. The updater proves the new build and puts it in place, all by
                # itself. The previous one stays beside it until the new one has started once.
                left = profile_digest(profile)
                deadline = time.monotonic() + 80
                while True:
                    observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                    if observed["CFBundleVersion"] == build or time.monotonic() > deadline:
                        break
                    time.sleep(0.1)
                kept = list(work.glob(".okp-update-*"))
                command("codesign", "--verify", "--deep", "--strict", app)
                if (observed["CFBundleVersion"] != build or observed["OKPSourceSHA"] != source
                        or len(kept) != 1 or not (kept[0] / ".previous").is_file() or restarted.exists()
                        or (profile / "rollback.json").exists() or running_from(app)
                        or profile_digest(profile) != left
                        or requests.count("/ok-player/macos/beta/latest.json") < 3
                        or result.get("left_before_restart") != control):
                    raise ValueError("An ordinary quit did not install the staged build, or opened something")
                result["installed_at_quit"] = True
                environment = {"OKP_VERIFY_UPDATE_PORT": str(server.server_port), "OKP_VERIFY_UPDATE_KEY": str(pubkey),
                               "OKP_VERIFY_UPDATE_RESTART_PROFILE": str(profile),
                               "OKP_UPDATE_RESTART_RECEIPT": str(work / "first-start")}
                # A first start that gets through takes the note away, so the second one stays.
                note = (kept[0] / ".previous").read_bytes()
                for start in ("first", "second"):
                    restarted.unlink(missing_ok=True)
                    pid, status = start_until_it_ends(app, environment)
                    through = json.loads(restarted.read_text()) if restarted.is_file() else {}
                    observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                    if (status != 0 or through.get("pid") != pid or through.get("build") != build
                            or observed["CFBundleVersion"] != build or (kept[0] / ".previous").exists()
                            or not (kept[0] / ".tried").is_file() or (profile / "rollback.json").exists()):
                        raise ValueError(f"The {start} good start of the installed build did not keep it")
                result["kept_after_a_good_start"] = through
                # The same installation once more, as if it had never been started. Now its first
                # start fails after the window, the video layer and the profile. The second one
                # becomes the previous build, in the same process.
                restarted.unlink()
                (kept[0] / ".previous").write_bytes(note)
                (kept[0] / ".tried").unlink()
                environment["OKP_VERIFY_UPDATE_FAIL_STARTUP"] = "1"
                _, status = start_until_it_ends(app, environment)
                refusal = json.loads((profile / "startup-refusal.json").read_text())
                if status != 42 or refusal["build"] != build or not (kept[0] / ".tried").is_file():
                    raise ValueError("The first start of the installed build did not fail as it was told")
                pid, status = start_until_it_ends(app, environment)
                back = json.loads((profile / "rollback.json").read_text())
                observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                command("codesign", "--verify", "--deep", "--strict", app)
                if (status != 0 or back["build"] != prior or back["pid"] != pid or observed["CFBundleVersion"] != prior
                        or f"Build {build} did not start" not in back["error"] or (kept[0] / ".previous").exists()):
                    raise ValueError("The second start did not go back to the previous build")
                result["went_back"] = back
            elif control in UPDATE_KEEPS_INSTALLED:
                # The updater exits on its own once the app has gone or refused;
                # give it time, then require that nothing was installed or relaunched.
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline and list(work.glob(".okp-update-*")):
                    time.sleep(0.1)
                time.sleep(3)
                observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                if (observed["CFBundleVersion"] != prior or tree_digest(app) != installed_tree
                        or restarted.exists() or (profile / "rollback.json").exists()
                        or list(work.glob(".okp-update-*")) or f"/{key}" not in requests
                        or (control == "withdrawn") != ("/fixture/withdraw" in requests)
                        or (control != "withdrawn" and result.get("left_before_restart") != control)):
                    raise ValueError(f"The {control} control changed, relaunched or left staging behind")
                result["installed_unchanged"] = True
            elif control == "wrong-certificate":
                observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                if (observed["CFBundleVersion"] != prior or restarted.exists()
                        or "staged_build" in result or f"/{key}" not in requests):
                    raise ValueError("The wrong certificate was not refused before replacement")
                result["refused_certificate"] = True
            else:
                receipt = profile / "rollback.json" if control == "rollback" else restarted
                deadline = time.monotonic() + 80
                while time.monotonic() < deadline and (not receipt.is_file() or list(work.glob(".okp-update-*"))):
                    time.sleep(0.1)
                running = json.loads(receipt.read_text())
                observed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                expected = prior if control == "rollback" else build
                if (running["pid"] == result["pid"] or running["build"] != expected
                        or observed["CFBundleVersion"] != expected or running["source_sha"] != source
                        or result["staged_sha256"] != content["sha256"]
                        or f"/{key}" not in requests or f"/{key}.sig" not in requests
                        or list(work.glob(".okp-update-*"))):
                    raise ValueError("The verified bundle did not replace or relaunch the installed app")
                if control == "rollback":
                    refusal = json.loads((profile / "startup-refusal.json").read_text())
                    if (refusal["build"] != build or refusal["source_sha"] != source
                            or refusal["pid"] in {running["pid"], result["pid"]}
                            or "before confirming startup" not in running["error"]):
                        raise ValueError("The candidate did not fail and relaunch the previous build")
                    result.update(rolled_back=running, failed_startup=refusal)
                else:
                    observed_quarantine = command("xattr", "-p", "com.apple.quarantine", app,
                                                  capture_output=True, text=True).stdout.strip()
                    if observed_quarantine != quarantine:
                        raise ValueError("The installed app's quarantine attribute was lost")
                    result.update(restarted=running, quarantine_preserved=True)
            return result
        finally:
            current_released.set()
            server.shutdown()
            thread.join()


def run_playback_settings_appearance(executable, scenario, video, profile, output, folder, appearance,
                                     negative_control):
    ineligible = video.with_name("playback-ineligible.mp4")
    (profile / "data/history.json").write_text(json.dumps({
        "version": 2,
        "files": {
            str(video): {
                "title": "Eligible playback", "position": 20.0, "duration": 60.0,
                "finished": False, "updated_at_unix": 1700000000,
            },
            str(ineligible): {
                "title": "Ineligible playback", "position": 1.5, "duration": 60.0,
                "finished": False, "updated_at_unix": 1700000001,
            },
        },
    }), encoding="utf-8")
    initial_settings = {
        "version": 2,
        "appearance": {"theme": "Auto"},
        "profile_extension": {"keep_playback_sibling": True},
    }
    path = profile / "config/settings.json"
    path.write_text(json.dumps(initial_settings), encoding="utf-8")

    phases = []
    for phase in PLAYBACK_SETTINGS_PHASES:
        phase_dir = folder / phase
        phase_dir.mkdir()
        result = run_process(executable, scenario, video, profile, output, phase_dir,
                             appearance, negative_control, phase)
        if result["status"] not in {"passed", "failed"}:
            return result
        phases.append(result)

    last = phases[-1]
    if not all(case.get("source_sha") == last.get("source_sha") and case.get("control") == last.get("control")
               for case in phases):
        return {**last, "status": "error", "error": "Playback Settings relaunches used different builds or controls"}

    with path.open(encoding="utf-8") as settings:
        profile_after = json.load(settings)
    failures = [failure for case in phases for failure in case["assertion_failures"]]
    preserved = (profile_after.get("appearance") == initial_settings["appearance"]
                 and profile_after.get("profile_extension") == initial_settings["profile_extension"])
    if not negative_control:
        playback = profile_after.get("playback", {})
        playback_ok = (playback.get("resume") is False
                       and playback.get("auto_advance") is False
                       and playback.get("repeat") == "off"
                       and playback.get("shuffle") is True
                       and abs(float(playback.get("volume", -1)) - 75.0) < 0.01
                       and not playback.get("gapless", False))
        if not preserved or not playback_ok:
            failures.append("settings_playback:profile_file")
    return {
        **last, "status": "failed" if failures else "passed",
        "exit_code": int(bool(failures)),
        "processes": [{"pid": case["pid"], "phase": case["phase"], "status": case["status"],
                       "exit_code": case["exit_code"]} for case in phases],
        "profile_preserved": preserved,
        "assertion_failures": failures,
        "checkpoints": [checkpoint for case in phases for checkpoint in case["checkpoints"]],
    }


def run_subtitle_settings_appearance(executable, scenario, video, profile, output, folder, appearance,
                                     negative_control):
    initial_settings = {
        "version": 2,
        "appearance": {"theme": "Auto"},
        "profile_extension": {"keep_subtitles_sibling": True},
    }
    path = profile / "config/settings.json"
    path.write_text(json.dumps(initial_settings), encoding="utf-8")

    phases = []
    for phase in SUBTITLE_SETTINGS_PHASES:
        phase_dir = folder / phase
        phase_dir.mkdir()
        result = run_process(executable, scenario, video, profile, output, phase_dir,
                             appearance, negative_control, phase)
        if result["status"] not in {"passed", "failed"}:
            return result
        phases.append(result)

    last = phases[-1]
    if not all(case.get("source_sha") == last.get("source_sha") and case.get("control") == last.get("control")
               for case in phases):
        return {**last, "status": "error", "error": "Subtitle Settings relaunches used different builds or controls"}

    with path.open(encoding="utf-8") as settings:
        profile_after = json.load(settings)
    failures = [failure for case in phases for failure in case["assertion_failures"]]
    preserved = (profile_after.get("appearance") == initial_settings["appearance"]
                 and profile_after.get("profile_extension") == initial_settings["profile_extension"])
    if not negative_control:
        subs = profile_after.get("subtitles", {})
        subs_ok = (abs(float(subs.get("scale", -1)) - 1.4) < 0.01
                   and int(subs.get("position", -1)) == 90
                   and subs.get("style") == "Contrast"
                   and subs.get("default_language") == "ru,rus"
                   and subs.get("auto_load_external") is False)
        if not preserved or not subs_ok:
            failures.append("settings_subtitles:profile_file")
    return {
        **last, "status": "failed" if failures else "passed",
        "exit_code": int(bool(failures)),
        "processes": [{"pid": case["pid"], "phase": case["phase"], "status": case["status"],
                       "exit_code": case["exit_code"]} for case in phases],
        "profile_preserved": preserved,
        "assertion_failures": failures,
        "checkpoints": [checkpoint for case in phases for checkpoint in case["checkpoints"]],
    }


def run_edit_and_relaunch(executable, scenario, video, profile, output, folder, appearance,
                          negative_control, phase_names):
    phases = []
    for phase in phase_names:
        phase_dir = folder / phase
        phase_dir.mkdir()
        result = run_process(executable, scenario, video, profile, output, phase_dir,
                             appearance, negative_control, phase)
        if result["status"] not in {"passed", "failed"}:
            return result
        phases.append(result)
    last = phases[-1]
    if (len({case["pid"] for case in phases}) != len(phases)
            or not all(case.get("source_sha") == last.get("source_sha")
                       and case.get("control") == last.get("control") for case in phases)):
        return {**last, "status": "error", "error": "Relaunch phases did not use separate processes of the same build and control"}
    failures = [failure for case in phases for failure in case["assertion_failures"]]
    return {
        **last, "status": "failed" if failures else "passed",
        "exit_code": int(bool(failures)),
        "processes": [{"pid": case["pid"], "phase": case["phase"], "status": case["status"],
                       "exit_code": case["exit_code"]} for case in phases],
        "assertion_failures": failures,
        "checkpoints": [checkpoint for case in phases for checkpoint in case["checkpoints"]],
    }


def run_advanced_settings_appearance(executable, scenario, video, profile, output, folder, appearance,
                                     negative_control):
    path = profile / "config/settings.json"
    initial = {
        "version": 2,
        "appearance": {"theme": "Auto"},
        "video": {"hwdec": "auto-safe"},
        "advanced": {"mpv_conf": "# Earlier setting\ndeband=no\n", "keybindings": "play-pause=P"},
        "profile_extension": {"keep": True},
    }
    path.write_text(json.dumps(initial), encoding="utf-8")
    phases = []
    for phase in ADVANCED_SETTINGS_PHASES:
        phase_dir = folder / phase
        phase_dir.mkdir()
        result = run_process(executable, scenario, video, profile, output, phase_dir,
                             appearance, negative_control, phase)
        if result["status"] not in {"passed", "failed"}:
            return result
        phases.append(result)

    final = phases[-1]
    if (len({case["pid"] for case in phases}) != len(phases)
            or any(case.get("source_sha") != final.get("source_sha")
                   or case.get("control") != final.get("control") for case in phases)):
        return {**final, "status": "error", "error": "Advanced Settings phases did not relaunch the same build"}

    after = json.loads(path.read_text(encoding="utf-8"))
    preserved = (all(after.get(key) == initial[key] for key in ("appearance", "video", "profile_extension"))
                 and after.get("advanced") == {"keybindings": initial["advanced"]["keybindings"]})
    failures = [failure for case in phases for failure in case["assertion_failures"]]
    if not preserved:
        failures.append("settings_advanced:reset_scope")
    return {
        **final, "status": "failed" if failures else "passed",
        "exit_code": int(bool(failures)),
        "processes": [{"pid": case["pid"], "phase": case["phase"], "status": case["status"],
                       "exit_code": case["exit_code"]} for case in phases],
        "profile_preserved": preserved,
        "assertion_failures": failures,
        "checkpoints": [checkpoint for case in phases for checkpoint in case["checkpoints"]],
    }


def run_appearance(executable, scenario, video, temporary, output, appearance, negative_control, ffmpeg=None,
                   source_sha=None):
    folder = output / appearance
    folder.mkdir()
    if is_unified(scenario.stem):
        try:
            return unified_driver().run_hosted(executable, scenario, video, temporary, folder,
                                               appearance, ffmpeg, source_sha)
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
            return {"appearance": appearance, "status": "error", "error": str(error)}
    profile = temporary / appearance
    for subdir in ("data", "config", "cache", "pictures"):
        (profile / subdir).mkdir(parents=True)
    if scenario.stem == "welcome-return":
        (profile / "data/history.json").write_text(json.dumps({
            "version": 2, "files": {
                "https://example.com/welcome-return.mp4": {
                    "title": "Earlier playback", "position": 30.0, "duration": 180.0,
                    "finished": False, "updated_at_unix": 1700000000,
                },
            },
        }), encoding="utf-8")
    if scenario.stem in {UPDATES, UPDATES_ROUTE}:
        return run_update_appearance(executable, scenario, video, profile, output, folder, appearance,
                                     negative_control, control="manual" if scenario.stem == UPDATES_ROUTE else "update")
    if scenario.stem == HISTORY_RETENTION:
        phases = []
        for phase in HISTORY_RETENTION_PHASES:
            phase_dir = folder / phase
            phase_dir.mkdir()
            result = run_process(executable, scenario, video, profile, output, phase_dir,
                                 appearance, negative_control, phase)
            if result["status"] not in {"passed", "failed"}:
                return result
            phases.append(result)
        last = phases[-1]
        if not all(case.get("source_sha") == last.get("source_sha") and case.get("control") == last.get("control")
                   for case in phases):
            return {**last, "status": "error", "error": "History retention relaunches used different builds or controls"}
        failures = [failure for case in phases for failure in case["assertion_failures"]]
        settings_path = profile / "config/settings.json"
        if not negative_control:
            try:
                saved = json.loads(settings_path.read_text(encoding="utf-8"))
                if saved.get("privacy", {}).get("history_retention_days") != 30:
                    failures.append("history_privacy_retention:relaunch_retention")
            except (OSError, ValueError):
                failures.append("history_privacy_retention:relaunch_retention")
        return {
            **last, "status": "failed" if failures else "passed",
            "exit_code": int(bool(failures)),
            "processes": [{"pid": case["pid"], "phase": case["phase"], "status": case["status"],
                           "exit_code": case["exit_code"]} for case in phases],
            "assertion_failures": failures,
            "checkpoints": [checkpoint for case in phases for checkpoint in case["checkpoints"]],
        }
    if scenario.stem == ADVANCED_SETTINGS:
        return run_advanced_settings_appearance(
            executable, scenario, video, profile, output, folder, appearance, negative_control
        )
    if scenario.stem == PLAYBACK_SETTINGS:
        return run_playback_settings_appearance(
            executable, scenario, video, profile, output, folder, appearance, negative_control
        )
    if scenario.stem == SUBTITLE_SETTINGS:
        return run_subtitle_settings_appearance(
            executable, scenario, video, profile, output, folder, appearance, negative_control
        )
    if scenario.stem == BOOKMARKS:
        return run_edit_and_relaunch(
            executable, scenario, video, profile, output, folder, appearance, negative_control, BOOKMARKS_PHASES
        )
    if scenario.stem == SHORTCUT_SETTINGS:
        return run_edit_and_relaunch(
            executable, scenario, video, profile, output, folder, appearance, negative_control, SHORTCUT_SETTINGS_PHASES
        )
    if scenario.stem != SETTINGS:
        return run_process(executable, scenario, video, profile, output, folder, appearance, negative_control,
                           ffmpeg=ffmpeg)

    path = profile / "config/settings.json"
    path.write_text(json.dumps(LEGACY_SETTINGS), encoding="utf-8")
    phases = []
    for phase in SETTINGS_PHASES:
        phase_dir = folder / phase
        phase_dir.mkdir()
        result = run_process(executable, scenario, video, profile, output, phase_dir,
                             appearance, negative_control, phase)
        if result["status"] not in {"passed", "failed"}:
            return result
        phases.append(result)

    last = phases[-1]
    with path.open(encoding="utf-8") as settings:
        profile_after = json.load(settings)
    preserved = (profile_after["playback"] == LEGACY_SETTINGS["playback"]
                 and profile_after["profile_extension"] == LEGACY_SETTINGS["profile_extension"]
                 and profile_after["appearance"]["accent_source"] == LEGACY_SETTINGS["appearance"]["accent_source"]
                 and profile_after["appearance"]["theme"] == "Auto")
    if not all(case.get("source_sha") == last.get("source_sha") and case.get("control") == last.get("control")
               for case in phases):
        return {**last, "status": "error", "error": "Settings relaunches used different builds or controls"}
    failures = [failure for case in phases for failure in case["assertion_failures"]]
    if not preserved:
        failures.append("settings_shell_appearance:unrelated_profile_fields")
    return {
        **last, "status": "failed" if failures else "passed",
        "exit_code": int(bool(failures)),
        "processes": [{"pid": case["pid"], "phase": case["phase"], "status": case["status"],
                       "exit_code": case["exit_code"]} for case in phases],
        "profile_preserved": preserved,
        "assertion_failures": failures,
        "checkpoints": [checkpoint for case in phases for checkpoint in case["checkpoints"]],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenario", nargs="?")
    parser.add_argument("--list", action="store_true")
    bundle = parser.add_mutually_exclusive_group()
    bundle.add_argument("--app", type=Path)
    bundle.add_argument("--zip", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--ffmpeg", type=Path, default=os.environ.get("OKP_VERIFY_FFMPEG"))
    parser.add_argument("--source-sha")
    parser.add_argument("--negative-control", action="store_true",
                        help="disconnect the selected scenario’s behavior in the verifier instance")
    args = parser.parse_args()
    scenarios = {path.stem: path for path in SCENARIOS.glob("*.json")}
    if args.list:
        print("\n".join(sorted(scenarios)))
        return 0
    if args.scenario not in scenarios:
        parser.error("unknown scenario; use --list")
    if args.negative_control and args.scenario not in CONTROLS:
        parser.error("this scenario has no negative control")
    scenario = scenarios[args.scenario]
    try:
        spec = read_scenario(scenario)
    except (OSError, KeyError, ValueError) as error:
        parser.error(str(error))
    output = args.output.absolute() if args.output else Path(tempfile.mkdtemp(prefix="okp-verify-result-"))
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        parser.error("--output must be empty")
    control = CONTROLS[args.scenario] if args.negative_control else "none"
    receipt = {"schema_version": 1, "scenario": spec["id"], "source_sha": args.source_sha, "control": control,
               "host": {"os": platform.system(), "version": platform.mac_ver()[0], "architecture": platform.machine()},
               "scenario_sha256": digest(scenario), "status": "error", "appearances": []}
    try:
        if platform.system() != "Darwin" or platform.machine() != "arm64":
            receipt["status"] = "blocked_environment"
            raise ValueError("This AppKit verifier requires Apple Silicon macOS")
        if is_unified(args.scenario) and (
                not args.zip or not args.source_sha or len(args.source_sha) != 40
                or any(char not in "0123456789abcdef" for char in args.source_sha)):
            raise ValueError("Unified hosted verification requires --zip and the full --source-sha")
        if not args.ffmpeg:
            raise ValueError("Set OKP_VERIFY_FFMPEG to the pinned ffmpeg executable")
        parent = None
        if is_unified(args.scenario):
            parent = command("/usr/bin/getconf", "DARWIN_USER_TEMP_DIR", capture_output=True, text=True).stdout.strip()
        with tempfile.TemporaryDirectory(prefix="okp-verify-", dir=parent) as work:
            temporary = Path(work).resolve() if parent else Path(work)
            executable = prepare_app(args, temporary, receipt)
            if spec["id"] == "about-identity" and not args.negative_control:
                receipt["about_expected"] = about_expected(executable, receipt)
            video = fixture(args.ffmpeg, temporary, spec, receipt)
            if spec["id"] == BACKGROUND_LAUNCH:
                evidence = receipt["launch_services"] = {}
                run_background_launch(executable, video, spec["observe_seconds"], evidence)
                receipt["status"] = "failed" if evidence["assertion_failures"] else "passed"
                return 1 if receipt["status"] == "failed" else 0
            if spec["id"] == PLAYBACK_CADENCE:
                evidence = receipt["cadence"] = {}
                run_cadence(executable, video, spec, temporary, evidence)
                (output / "cadence.json").write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n")
                receipt["status"] = "failed" if evidence["assertion_failures"] else "passed"
                return 1 if receipt["status"] == "failed" else 0
            if spec["id"] in {"open-files-folders", "ok-player-links", "integration-browser-and-companion"}:
                command("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework"
                        "/Support/lsregister", "-f", executable.parents[2])
            for appearance in spec["appearances"]:
                result = run_appearance(executable, scenario, video, temporary, output, appearance,
                                        args.negative_control, ffmpeg=args.ffmpeg, source_sha=args.source_sha)
                if result["status"] in {"passed", "failed"}:
                    if result.get("source_sha") != receipt["bundle_source_sha"]:
                        result.update(status="error", error="Running bundle SHA differed from the relocated package")
                    elif result.get("control") != control:
                        result.update(status="error", error="App did not report the requested control mode")
                    elif "about_expected" in receipt:
                        check_about_copy(result, receipt["about_expected"])
                receipt["appearances"].append(result)
            states = {result["status"] for result in receipt["appearances"]}
            if spec["id"] == UPDATES and not args.negative_control and states == {"passed"}:
                receipt["additional_controls"] = []
                for case in ("wrong-certificate", "rollback", UPDATE_AT_QUIT, *UPDATE_KEEPS_INSTALLED):
                    profile, folder = temporary / case, output / case
                    folder.mkdir()
                    for directory in ("data", "config", "cache", "pictures"):
                        (profile / directory).mkdir(parents=True)
                    result = run_update_appearance(executable, scenario, video, profile, output, folder,
                                                   "light", False, control=case)
                    if result.get("source_sha") != receipt["bundle_source_sha"]:
                        result.update(status="error", error="Update control ran a different source SHA")
                    result["update_control"] = case
                    receipt["additional_controls"].append(result)
                    states.add(result["status"])
            receipt["status"] = next((state for state in ("error", "blocked_environment", "failed") if state in states), "passed")
            if args.negative_control and spec["id"] != UPDATES and receipt["status"] in {"passed", "failed"}:
                if spec["id"] == "subtitle-lift":
                    expected_failures = {
                        f"subtitle_clearance:{step['name']}" for step in spec["steps"]
                        if step.get("expect") == "clearance"
                    }
                elif spec["id"] in TRACK_CONTROLS:
                    expected_failures = {"track_switcher:pin"}
                elif spec["id"] in ACTION_CONTROLS:
                    expected_failures = ACTION_CONTROLS[spec["id"]][1]
                elif spec["id"] == SETTINGS:
                    expected_failures = {"settings_shell_appearance:light-relaunch"}
                else:
                    checkpoints = {
                        "window-fullscreen": ["fullscreen", "restored"],
                        "window-fit": ["fit-4k", "fit-portrait"],
                        "window-float": ["pinned", "pinned-after-fullscreen"],
                    }
                    prefix = spec["id"].replace("-", "_")
                    expected_failures = {f"{prefix}:{name}" for name in checkpoints[spec["id"]]}
                if not all(expected_failures <= set(result["assertion_failures"])
                           for result in receipt["appearances"]):
                    receipt.update(status="error", error="Negative control did not expose all expected failures in both themes")
                if spec["id"] in {SETTINGS, PLAYBACK_SETTINGS, SUBTITLE_SETTINGS, ADVANCED_SETTINGS, SHORTCUT_SETTINGS,
                                  "subtitle-extended", "settings-video",
                                  *ABOUT_CONTROLS, *QUEUE_CONTROLS, *HISTORY_CONTROLS,
                                  *CHAPTERS_CONTROLS, "compact-music", "lyrics-sidecar", "lyrics-lookup",
                                  "capture-clean-and-subtitled", "save-online-video", "settings-audio",
                                  "media-information", UPDATES_ROUTE} and any(
                    set(result["assertion_failures"]) != expected_failures for result in receipt["appearances"]
                ):
                    receipt.update(status="error", error="Negative control failed unrelated assertions")
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        receipt["error"] = str(error)
    finally:
        verdict = output / "result.json"
        verdict.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
        print(f"{receipt['status']}: {verdict}", flush=True)
    return {"passed": 0, "failed": 1}.get(receipt["status"], 2)


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Build an exact Forgejo commit and run its macOS scenario on GitHub-hosted Apple Silicon."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile
import uuid
import zipfile

ROOT = Path(__file__).resolve().parent.parent
FORGEJO = "https://git.oklabs.uk/BeFeast/ok-player.git"
GITHUB = "BeFeast/ok-player"
FULL_SHA = re.compile(r"[0-9a-f]{40}")
CONTROLS = {
    "subtitle-lift": "subtitle_clearance_disabled",
    "window-chrome": "title_misaligned",
    "window-fullscreen": "video_fullscreen_disabled",
    "window-fit": "initial_fit_disabled",
    "window-float": "floating_level_disabled",
    "osc-layout": "slot_collapse_disabled",
    "osc-idle-and-pins": "panel_pin_disabled",
    "osc-volume-speed": "volume_wheel_disabled",
    "osc-volume-reset": "volume_unity_reset_disabled",
    "osc-status": "copy_details_disabled",
    "settings-shell-appearance": "appearance_persistence_disabled",
    "settings-playback": "playback_persistence_disabled",
    "settings-subtitles": "subtitle_style_apply_disabled",
    "subtitle-extended": "subtitle_secondary_guard_and_clearance_disabled",
    "settings-advanced": "mpv_config_live_apply_and_presentation_disabled",
    "updates-status": "bad_manifest_signature",
    "settings-updates-route": "updates_search_route_disabled",
    "audio-switcher": "track_pin_disabled",
    "queue-show": "queue_pin_disabled",
    "queue-edit": "queue_move_disabled",
    "queue-single": "queue_add_disabled",
    "queue-clear": "queue_clear_disabled",
    "chapters-interval-markers": "interval_markers_disabled",
    "queue-modes-m3u": "auto_advance_toggle_disabled",
    "subtitle-switcher": "track_pin_disabled",
    "welcome-first-run": "welcome_focus_disabled",
    "welcome-return": "inactive_video_visible",
    "open-files-folders": "folder_picker_files_enabled",
    "open-drag-drop": "welcome_drop_highlight_disabled",
    "open-direct-url": "open_url_invalid_replaces_playback",
    "open-youtube": "youtube_missing_tooling_unhandled",
    "context-idle-and-playback": "context_clamp_disabled",
    "command-keyboard": "text_priority_disabled",
    "command-companion-space": "companion_space_disabled",
    "about-identity": "about_copy_disabled",
    "about-geometry": "about_owner_cleanup_disabled",
    "about-first-activation": "settings_screen_anchor_disabled",
    "window-drag": "window_drag_disabled",
    "welcome-resume-shelf": "history_poster_disabled",
    "history-page": "history_pagination_disabled",
    "welcome-private-and-drop": "private_session_toggle_disabled",
    "history-privacy-retention": "history_retention_persistence_disabled",
    "history-remove-trash-clear": "history_trash_failure_removes_row",
    "compact-music": "music_auto_entry_disabled",
    "lyrics-sidecar": "lyrics_active_highlight_disabled",
    "lyrics-lookup": "lyrics_lookup_cancel_disabled",
    "karaoke-stems": "karaoke_cancel_disabled",
    "karaoke-vocal-blend": "karaoke_blend_disabled",
    "karaoke-service-settings": "karaoke_service_test_disabled",
    "remote-control-settings": "remote_control_switch_disabled",
    "karaoke-live-progress": "karaoke_live_ws_refused",
    "karaoke-history": "karaoke_history_badge_hidden",
    "ok-player-links": "ok_player_link_validation_disabled",
    "system-media-controls": "system_media_controls_disabled",
    "system-repeat-shuffle": "remote_playlist_modes_disabled",
    "integration-browser-and-companion": "integration_status_misreported",
    "chapters-panel": "chapter_arrows_disabled",
    "chapter-thumbnails": "seek_preview_stale_guard_disabled",
    "bookmarks": "bookmark_private_guard_disabled",
    "settings-integration": "replay_cache_limit_persistence_disabled",
    "integration-replay-cache": "replay_cache_cleared_before_reopen",
    "osc-seek-and-ab": "ab_loop_disabled",
    "capture-export-clip": "clip_export_stream_blocked",
}


def git(*args):
    return subprocess.check_output(["git", "-C", ROOT, *args], text=True, timeout=90).strip()


def main():
    scenarios = {path.stem for path in (ROOT / "macos/verification").glob("*.json")}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenario", nargs="?")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--sha", help="full, published Forgejo SHA (default: Forgejo main)")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--negative-control", action="store_true",
                        help="disconnect the selected scenario’s behavior in the verifier instance")
    args = parser.parse_args()
    if args.list:
        print("\n".join(sorted(scenarios)))
        return 0
    if args.scenario not in scenarios:
        parser.error("unknown scenario; use --list")
    if args.negative_control and args.scenario not in CONTROLS:
        parser.error("this scenario has no negative control")
    if args.sha is not None and not FULL_SHA.fullmatch(args.sha):
        parser.error("--sha must be a full 40-character Forgejo SHA")
    try:
        main_sha = git("ls-remote", FORGEJO, "refs/heads/main").split()[0]
        sha = args.sha or main_sha
        git("fetch", "--no-tags", "--no-write-fetch-head", FORGEJO, sha, main_sha)
        # The packaged-app protocol is carried by the tested commit.
        git("cat-file", "-e", f"{sha}:macos/verification/{args.scenario}.json")
    except (OSError, subprocess.SubprocessError, ValueError, IndexError) as error:
        parser.exit(2, f"Cannot resolve a Forgejo commit with the requested scenario: {error}\n")
    env = os.environ.copy()
    if not env.get("MAC_CI_GITHUB_TOKEN"):
        try:
            env["MAC_CI_GITHUB_TOKEN"] = subprocess.check_output(
                ["gh", "auth", "token", "--hostname", "github.com"], text=True, timeout=10).strip()
        except (OSError, subprocess.SubprocessError):
            parser.exit(2, "Set MAC_CI_GITHUB_TOKEN or authenticate gh with GitHub workflow access.\n")

    output = args.output.absolute() if args.output else Path(tempfile.mkdtemp(prefix="okp-macos-verify-"))
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        parser.error("--output must be empty")
    tag = "negative-" if args.negative_control else ""
    ref = f"mac-ci/verify/{args.scenario}/{tag}{uuid.uuid4().hex}"
    run = subprocess.run([
        sys.executable, str(ROOT / "scripts/mac-ci-bridge.py"), "run",
        "--sha", sha, "--main", main_sha, "--ref", ref, "--repo", str(ROOT), "--github-repo", GITHUB,
        "--download-dir", str(output), "--summary", str(output / "hosted-run.md"),
    ], env={**env, "PYTHONUNBUFFERED": "1"})
    verdict = output / "verify/result.json"
    try:
        if not verdict.is_file():
            verdict.parent.mkdir(exist_ok=True)
            verdict.write_text(json.dumps({
                "schema_version": 1, "scenario": args.scenario, "source_sha": sha,
                "status": "error", "error": "Hosted run did not return a scenario verdict",
            }, indent=2) + "\n")
        result = json.loads(verdict.read_text())
        status = result["status"]
        print(f"{status}: {verdict}", flush=True)
        if result["source_sha"] != sha or result["scenario"] != args.scenario:
            raise ValueError("Returned verdict names the wrong source or scenario")
        if status in ("passed", "failed"):
            control = CONTROLS[args.scenario] if args.negative_control else "none"
            if result["control"] != control:
                raise ValueError("Returned verdict names the wrong control mode")
            if (output / "source-sha.txt").read_text().strip() != sha:
                raise ValueError("Returned artifact names the wrong Forgejo SHA")
            archive = output / "ok-player-macos-arm64.zip"
            archive_hash = hashlib.sha256()
            with archive.open("rb") as stream:
                for data in iter(lambda: stream.read(1024 * 1024), b""):
                    archive_hash.update(data)
            archive_digest = archive_hash.hexdigest()
            if result["app_zip_sha256"] != archive_digest or archive_digest != (
                    output / "SHA256SUMS.txt").read_text().split()[0]:
                raise ValueError("Returned verdict is not bound to the app ZIP")
            with zipfile.ZipFile(archive) as package:
                info = plistlib.loads(package.read("OK Player.app/Contents/Info.plist"))
            if info["OKPSourceSHA"] != sha:
                raise ValueError("The downloaded ZIP embeds a different source SHA")
            if args.scenario == "background-launch":
                focus = result["launch_services"]
                if status == "passed" and (
                    [sample["second"] for sample in focus["samples"]] != list(range(61))
                    or not all(focus[key] for key in ("media_opened", "alive_at_end", "foreground_reopen"))
                ):
                    raise ValueError("Incomplete Launch Services evidence")
            elif args.scenario == "playback-cadence":
                cadence = result["cadence"]
                if status == "passed" and not all("presented_fps" in case for case in cadence["passes"]):
                    raise ValueError("Incomplete playback cadence evidence")
            elif {case["appearance"] for case in result["appearances"]} != {"light", "dark"}:
                raise ValueError("The hosted verdict is missing an appearance")
            for appearance in [*result["appearances"], *result.get("additional_controls", [])]:
                for checkpoint in appearance["checkpoints"]:
                    png = verdict.parent / checkpoint["png"]
                    if not png.is_relative_to(verdict.parent) or ".." in png.parts:
                        raise ValueError("Invalid PNG path in the hosted verdict")
                    if hashlib.sha256(png.read_bytes()).hexdigest() != checkpoint["png_sha256"]:
                        raise ValueError(f"Screenshot checksum mismatch: {png.name}")
        if status == "passed" and run.returncode == 0:
            return 0
        if status == "failed" and run.returncode == 1:
            return 1
    except (OSError, ValueError, KeyError, IndexError, TypeError,
            plistlib.InvalidFileException, zipfile.BadZipFile) as error:
        print(f"Invalid hosted evidence: {error}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())

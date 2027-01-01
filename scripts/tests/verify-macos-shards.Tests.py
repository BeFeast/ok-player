#!/usr/bin/env python3
"""Tests for sharded macOS 2x verification planning, execution, and aggregation."""
from collections import Counter
from contextlib import redirect_stdout
import ctypes
import functools
import hashlib
import http.client
import http.server
import importlib.util
import io
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import shutil
import runpy
import socket
import stat
import string
import struct
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
import zipfile
import zlib
from unittest.mock import patch
from urllib.parse import urlencode

if sys.platform == "darwin":
    # A test gives the scripts an SDKROOT that is not there. The python3 in /usr/bin of a Mac then
    # asks the system to install the Command Line Tools, in a window on the screen of its user.
    sys.exit("verify-macos-shards.Tests.py runs on Linux only: on a Mac it opens the installer of the "
             "Command Line Developer Tools. Nothing was tested.")

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "verify-macos-shards.py"
spec = importlib.util.spec_from_file_location("verify_macos_shards", SCRIPT)
shards_mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = shards_mod
spec.loader.exec_module(shards_mod)

SHA = "a" * 40


def make_fake_repo(base, scenarios, controls, updates_id="updates-status"):
    """Create a minimal repo layout with verification JSONs and a local verifier module."""
    verify_dir = base / "macos" / "verification"
    verify_dir.mkdir(parents=True, exist_ok=True)
    for name in scenarios:
        (verify_dir / f"{name}.json").write_text(
            json.dumps({"schema_version": 1, "id": name}) + "\n", encoding="utf-8"
        )
    scripts_dir = base / "scripts"
    scripts_dir.mkdir(parents=True, exist_ok=True)
    (scripts_dir / "verify-macos-local.py").write_text(
        f"CONTROLS = {controls!r}\nUPDATES = {updates_id!r}\n",
        encoding="utf-8",
    )
    return base


def make_fake_verifier(path, fail_tasks=()):
    """Write a stub scripts/verify executable that produces realistic verdicts, screenshots, and logs."""
    script = f"""#!/usr/bin/env python3
import argparse, json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("scenario")
parser.add_argument("--source-sha", required=True)
parser.add_argument("--zip", required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--negative-control", action="store_true")
args = parser.parse_args()

fail_tasks = set({list(fail_tasks)!r})
task_id = f"{{args.scenario}}-negative" if args.negative_control else args.scenario
args.output.mkdir(parents=True, exist_ok=True)

for theme in ("light", "dark"):
    theme_dir = args.output / theme
    theme_dir.mkdir(parents=True, exist_ok=True)
    (theme_dir / "checkpoint.png").write_bytes(b"PNG" + task_id.encode() + theme.encode())
    (theme_dir / "app.log").write_text(f"app log for {{task_id}} {{theme}}\\n", encoding="utf-8")

if task_id in fail_tasks:
    status = "error"
    exit_code = 2
elif args.negative_control and args.scenario != "updates-status":
    status = "failed"
    exit_code = 1
else:
    status = "passed"
    exit_code = 0

verdict = {{
    "schema_version": 1,
    "scenario": args.scenario,
    "source_sha": args.source_sha,
    "control": "stub_control" if args.negative_control else "none",
    "status": status,
}}
(args.output / "result.json").write_text(json.dumps(verdict, indent=2) + "\\n", encoding="utf-8")
print(f"{{status}}: {{args.output / 'result.json'}}")
raise SystemExit(exit_code)
"""
    path.write_text(script, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


UNIT_STAGES = {part: stages for part, (_, stages) in shards_mod.UNIT_PARTS.items()}


def make_unit_evidence(folder, part, source_sha=SHA, stages=None, failing=None):
    """What run-unit leaves behind: the record of a unit test part and the log of each stage."""
    stages = UNIT_STAGES[part] if stages is None else stages
    (folder / "unit-meta").mkdir(parents=True, exist_ok=True)
    (folder / "unit-tests").mkdir(exist_ok=True)
    for stage in stages:
        (folder / "unit-tests" / f"{stage}.log").write_text(f"log of {stage}\n")
    (folder / "unit-meta" / f"unit-{part}.json").write_text(json.dumps({
        "part": part, "name": shards_mod.UNIT_PARTS[part][0], "source_sha": source_sha,
        "stages": [{"stage": stage, "exit": int(stage == failing), "seconds": 1.0} for stage in stages]}))
    return folder


def make_all_unit_evidence(shards_dir):
    for part in UNIT_STAGES:
        make_unit_evidence(shards_dir / f"units-{part}", part)


def make_fake_build_dir(build_dir, source_sha=SHA):
    build_dir.mkdir(parents=True, exist_ok=True)
    archive_bytes = b"fake-macos-app-zip-bytes"
    (build_dir / "ok-player-macos-arm64.zip").write_bytes(archive_bytes)
    digest = hashlib.sha256(archive_bytes).hexdigest()
    (build_dir / "SHA256SUMS.txt").write_text(f"{digest}  ok-player-macos-arm64.zip\n", encoding="utf-8")
    (build_dir / "source-sha.txt").write_text(source_sha + "\n", encoding="utf-8")
    (build_dir / "version.txt").write_text("0.11.0 (1.42)\n", encoding="utf-8")
    (build_dir / "signing.txt").write_text("mode=ad-hoc\n", encoding="utf-8")
    (build_dir / "build.log").write_text("built\n", encoding="utf-8")
    snaps = build_dir / "snapshots"
    snaps.mkdir(parents=True, exist_ok=True)
    (snaps / "window-light.png").write_bytes(b"PNG-window-light")
    return digest


class DiscoveryAndShardingTests(unittest.TestCase):
    def test_discovers_every_repo_scenario_and_negative_control(self):
        tasks = shards_mod.discover_tasks(ROOT)
        verifier = shards_mod.load_local_verifier(ROOT)
        repo_scenarios = sorted(p.stem for p in (ROOT / "macos" / "verification").glob("*.json")
                                if json.loads(p.read_text()).get("hosted_suite", True))
        self.assertNotIn("playback-cadence", repo_scenarios, "on-request scenarios stay out of the suite")
        positives = [t for t in tasks if not t.negative_control]
        negatives = [t for t in tasks if t.negative_control]

        self.assertEqual([t.scenario for t in positives], repo_scenarios)
        self.assertEqual([t.scenario for t in negatives], sorted(verifier.CONTROLS))
        self.assertEqual(len(tasks), len(repo_scenarios) + len(verifier.CONTROLS))
        for task in positives:
            self.assertEqual(task.expected_exit, 0)
            self.assertEqual(task.output_name, task.scenario)
        for task in negatives:
            expected = 0 if task.scenario == verifier.UPDATES else 1
            self.assertEqual(task.expected_exit, expected, task.task_id)
            self.assertEqual(task.output_name, f"{task.scenario}-negative")

    def test_orphan_control_without_json_is_rejected(self):
        with tempfile.TemporaryDirectory() as scratch:
            repo = make_fake_repo(
                Path(scratch),
                scenarios=["alpha"],
                controls={"alpha": "ctrl_a", "ghost": "ctrl_ghost"},
            )
            with self.assertRaisesRegex(ValueError, "ghost"):
                shards_mod.discover_tasks(repo)

    def test_plan_shards_is_deterministic_balanced_and_complete(self):
        tasks = shards_mod.discover_tasks(ROOT)
        first = shards_mod.plan_shards(tasks, shards_mod.DEFAULT_SHARD_COUNT)
        second = shards_mod.plan_shards(tasks, shards_mod.DEFAULT_SHARD_COUNT)
        self.assertEqual(first, second)
        self.assertEqual(len(first), shards_mod.DEFAULT_SHARD_COUNT)

        flattened = [task.task_id for bucket in first for task in bucket]
        self.assertEqual(len(flattened), len(tasks))
        self.assertEqual(set(flattened), {task.task_id for task in tasks})

        totals = [sum(task.estimated_seconds for task in bucket) for bucket in first]
        ideal = sum(totals) / len(totals)
        # LPT packing on 84 tasks should keep every shard within 15s of the ideal average.
        self.assertLessEqual(max(totals) - min(totals), 15.0, totals)
        self.assertLess(max(totals), ideal + 15.0, totals)

    def test_hosted_plan_separates_the_two_longest_verifications(self):
        # In run 50222053731 the update scenario took 131s and a single
        # Jellyfin tools attempt took 339s. Both ran on the same worker,
        # where cancellation left 25 tasks unstarted.
        tasks = shards_mod.discover_tasks(ROOT)
        plan = shards_mod.plan_shards(tasks, shards_mod.DEFAULT_SHARD_COUNT)
        placement = {task.task_id: i for i, bucket in enumerate(plan) for task in bucket}
        self.assertNotEqual(placement["updates-status"], placement["unified-jellyfin-tools"])

    def test_no_part_of_the_hosted_plan_takes_longer_than_five_minutes(self):
        tasks = shards_mod.discover_tasks(ROOT)
        parts = shards_mod.plan_shards(tasks, shards_mod.DEFAULT_SHARD_COUNT)
        seconds = [sum(task.estimated_seconds for task in part) for part in parts]
        # A claim and an upload take 6 seconds, and a busy Mac was up to 7 % slower than usual.
        self.assertLess(max(seconds) * 1.07 + 6, 5 * 60)
        measured = [task for task in tasks if task.task_id in shards_mod.MEASURED_TASK_SECONDS]
        self.assertGreater(len(measured), 0.9 * len(tasks), "a plan of guesses is no plan")

    def test_validate_shard_plan_fails_if_a_scenario_is_dropped(self):
        tasks = shards_mod.discover_tasks(ROOT)
        shards = shards_mod.plan_shards(tasks, 4)
        dropped = shards[0][0]
        broken = [shards[0][1:], *shards[1:]]
        with self.assertRaisesRegex(ValueError, f"dropped task.*{dropped.task_id}"):
            shards_mod.validate_shard_plan(tasks, broken)

    def test_validate_shard_plan_fails_if_a_scenario_is_duplicated(self):
        tasks = shards_mod.discover_tasks(ROOT)
        shards = shards_mod.plan_shards(tasks, 4)
        duplicated = shards[0][0]
        broken = [shards[0], [*shards[1], duplicated], *shards[2:]]
        with self.assertRaisesRegex(ValueError, f"duplicated task.*{duplicated.task_id}"):
            shards_mod.validate_shard_plan(tasks, broken)

    def test_unmeasured_new_scenario_is_scheduled_with_default_weight(self):
        with tempfile.TemporaryDirectory() as scratch:
            repo = make_fake_repo(
                Path(scratch),
                scenarios=["brand-new-slice", "another-new-slice"],
                controls={"brand-new-slice": "new_ctrl"},
            )
            tasks = shards_mod.discover_tasks(repo)
            self.assertEqual(len(tasks), 3)
            self.assertTrue(all(t.estimated_seconds == shards_mod.DEFAULT_TASK_SECONDS for t in tasks))
            shards = shards_mod.plan_shards(tasks, 2)
            self.assertEqual({t.task_id for b in shards for t in b},
                             {"brand-new-slice", "brand-new-slice-negative", "another-new-slice"})


class LocalCheckpointTests(unittest.TestCase):
    def test_shortcuts_keeps_all_checkpoints_across_a_real_relaunch_boundary(self):
        verifier = shards_mod.load_local_verifier(ROOT)
        scenario = ROOT / "macos" / "verification" / "settings-shortcuts.json"
        names_by_phase = {
            "edit": ["shortcut-conflict"],
            "relaunch": ["shortcut-context-hints", "shortcut-defaults"],
        }
        control, expected = verifier.ACTION_CONTROLS[scenario.stem]
        with tempfile.TemporaryDirectory() as scratch:
            output = Path(scratch)
            for appearance in ("light", "dark"):
                for negative in (False, True):
                    with self.subTest(appearance=appearance, negative=negative):
                        folder = output / f"{appearance}-{int(negative)}"
                        folder.mkdir()

                        def app(argv, **_):
                            flags = dict(arg.split("=", 1) for arg in argv[1:] if "=" in arg)
                            phase = flags["--verify-phase"]
                            self.assertEqual(Path(flags["--verify-profile"]), folder / "profile")
                            phase_output = Path(flags["--verify-output"])
                            checkpoints = []
                            for name in names_by_phase[phase]:
                                png = f"{name}.png"
                                (phase_output / png).write_bytes(name.encode())
                                checkpoints.append({"name": name, "png": png})
                            failed = negative and phase == "edit"
                            (phase_output / "app-result.json").write_text(json.dumps({
                                "status": "failed" if failed else "passed",
                                "phase": phase, "pid": 101 if phase == "edit" else 102,
                                "source_sha": "candidate", "control": control if negative else "none",
                                "checkpoints": checkpoints, "assertion_failures": sorted(expected) if failed else [],
                            }), encoding="utf-8")
                            return subprocess.CompletedProcess(argv, int(failed))

                        with patch.object(verifier.subprocess, "run", side_effect=app):
                            result = verifier.run_edit_and_relaunch(
                                Path("test-app"), scenario, Path("test-fixture"), folder / "profile",
                                output, folder, appearance, negative, verifier.SHORTCUT_SETTINGS_PHASES,
                            )
                        self.assertEqual(result["status"], "failed" if negative else "passed", result.get("error"))
                        self.assertEqual(set(result["assertion_failures"]), expected if negative else set())
                        self.assertEqual([case["pid"] for case in result["processes"]], [101, 102])
                        self.assertEqual([point["name"] for point in result["checkpoints"]],
                                         ["shortcut-conflict", "shortcut-context-hints", "shortcut-defaults"])

    def test_video_settings_accepts_the_five_ordered_checkpoints_in_both_modes(self):
        verifier = shards_mod.load_local_verifier(ROOT)
        scenario = ROOT / "macos" / "verification" / "settings-video.json"
        names = [
            "settings-video-picture", "settings-video-screenshots",
            "player-rotated-frame", "player-fitted-frame", "settings-video-hdr",
        ]
        with tempfile.TemporaryDirectory() as scratch:
            output = Path(scratch)
            for appearance in ("light", "dark"):
                for negative in (False, True):
                    with self.subTest(appearance=appearance, negative=negative):
                        folder = output / f"{appearance}-{int(negative)}"
                        folder.mkdir()
                        status = "failed" if negative else "passed"
                        checkpoints = []
                        for name in names:
                            png = f"{name}.png"
                            (folder / png).write_bytes(name.encode())
                            checkpoints.append({"name": name, "png": png})
                        (folder / "app-result.json").write_text(json.dumps({
                            "status": status,
                            "checkpoints": checkpoints,
                            "assertion_failures": ["settings_video:rendered_rotation"] if negative else [],
                        }), encoding="utf-8")
                        with patch.object(verifier.subprocess, "run", return_value=subprocess.CompletedProcess([], int(negative))):
                            result = verifier.run_process(
                                Path("test-app"), scenario, Path("test-fixture"), folder / "profile",
                                output, folder, appearance, negative,
                            )

                        self.assertEqual(result["status"], status, result.get("error"))
                        self.assertEqual([point["name"] for point in result["checkpoints"]], names)
                        for point in result["checkpoints"]:
                            self.assertEqual(point["png_sha256"], verifier.digest(output / point["png"]))


# Native interaction records for the ten one-step specs. Fixture success
# alone cannot establish that the app actually ran the requested case.
UNIFIED_INTERACTIONS = {
    "unified-copies": "verified-local-copy", "unified-finder": "native-open-event",
    "unified-folders": "folder-scope", "unified-history": "close-private-reopen-eof",
    "unified-jellyfin-tools": "jellyfin-quick-connect", "unified-libraries": "library-access",
    "unified-queue": "play-next", "unified-series": "explicit-next-episode",
    "unified-shelf": "shelf-groups", "jellyfin-history": "verified-jellyfin-viewing",
}


def exercise_loopback(name, video, port):
    """Drive each real HTTP handler from the substitute app, including its request accounting."""
    fixture = runpy.run_path(str(ROOT / "scripts/verify-jellyfin-history.py"))
    movie, edition = fixture["hover"].MOVIE, fixture["hover"].EDITION
    auth = 'Token="fixture"'
    folders = "Items?" + urlencode(fixture["hover"].FOLDER_LIST)

    def request(path, data=None, **headers):
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
        try:
            connection.request("GET" if data is None else "POST", "/" + path, data, {"Authorization": auth, **headers})
            response = connection.getresponse()
            assert response.status in (200, 204, 206), (path, response.status)
            response.read()
        finally:
            connection.close()

    if name != "unified-libraries":
        request(folders)
    if name == "unified-jellyfin-tools":
        request(f"Videos/{movie}/Trickplay/160/0.jpg?mediaSourceId={edition}")
        for track in (0, 1):
            request(f"Videos/{movie}/{edition}/Subtitles/{track}/0/Stream.srt")
    elif name == "unified-series":
        for i, number in enumerate((4, 4, 5)):
            item, source = fixture["EPISODES"][number], fixture["EDITIONS"][number]
            # The player opens a film with one byte, or with the whole first range when it knows the size.
            last = video.stat().st_size - 1 if i else 0
            request(f"Videos/{item}/stream?mediaSourceId={source}", Range=f"bytes=0-{last}")
            request(f"Shows/{fixture['SHOW']}/Episodes?startItemId={item}&limit=2&isMissing=false")
            if not i:
                request("Items?searchTerm=Midnight+Line")
                request(f"Items/{item}/Ancestors")
    elif name == "unified-libraries":
        lib = fixture["Libraries"]

        def page(node, private=False, offset=0, music="", sort="&sortBy=SortName&sortOrder=Ascending"):
            request(f"Items?parentId={node['Id']}&startIndex={offset}&limit=36&enableTotalRecordCount=true"
                    f"&collapseBoxSetItems=false&recursive={str(bool(music)).lower()}"
                    f"&enableUserData={str(not (private or music)).lower()}{music}{sort}")

        views = "UserViews?includeExternalContent=false"
        ancestry = f"Items/{lib.studio['Id']}/Ancestors"
        for viewer in ("Viewer", "Guest"):
            auth = ""
            request("Users/AuthenticateByName", json.dumps({"Username": viewer, "Pw": "fixture"}))
            auth = f'Token="{lib.accounts[viewer][1]}"'
            request(views)
            request(folders)
            if viewer == "Viewer":
                page(lib.vinyl)
                request(ancestry)
                page(lib.studio)
                page(lib.album, sort="")
                page(lib.album, offset=36, sort="")
                page(lib.live,
                     music="&includeItemTypes=MusicAlbum&sortBy=AlbumArtist,ProductionYear,SortName"
                           "&sortOrder=Ascending,Ascending,Ascending",
                     sort="")
                page(lib.stage,
                     music="&includeItemTypes=Audio&sortBy=ParentIndexNumber,IndexNumber,SortName&sortOrder=Ascending",
                     sort="")
            page(lib.cinema)
            if viewer == "Viewer":
                film = lib.pages[lib.cinema["Id"]][1][0]["Id"]
                request(f"Items/{film}/PlaybackInfo")
                request(f"Items?ids={film}&fields=People&enableUserData=false")
                request(f"Items/{film}/Similar?limit=16&fields=Tags&enableUserData=true")
                request(views)
                page(lib.cinema)
                page(lib.vinyl, private=True)
                request(ancestry)
            request("Sessions/Logout", b"")
    else:
        for _ in range(2):
            request(f"UserItems/{movie}/UserData")
            if name == "unified-copies":
                for byte_range, etag in fixture["comparison_ranges"](video.stat().st_size):
                    request(f"Videos/{movie}/stream", Range=byte_range, **({"If-Range": etag} if etag else {}))
        request("Sessions/Playing/Stopped", json.dumps({
            "ItemId": movie, "MediaSourceId": edition, "PositionTicks": 90_000_000, "Failed": False,
        }))


def snapshot_png(width, height):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    rows = (b"\0" + b"\x11\x22\x33\xff" * width) * height
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def run_unified_case(fault=None):
    """Exercise the real ZIP verifier. Stand in only for platform commands and the AppKit process."""
    verifier = shards_mod.load_local_verifier(ROOT)
    calls = []
    profiles = []
    encoder = Path(os.environ["OKP_VERIFY_FFMPEG"])
    fixture_sha = hashlib.sha256(b"synthetic").hexdigest()

    def run(argv, **kwargs):
        cmd = str(argv[0])
        if cmd == "/usr/bin/getconf":
            assert argv[1] == "DARWIN_USER_TEMP_DIR"
            return subprocess.CompletedProcess(argv, 0, stdout=tempfile.gettempdir())
        if cmd == "ditto":
            assert argv[1:3] == ("-x", "-k")
            with zipfile.ZipFile(argv[-2]) as archive:
                archive.extractall(argv[-1])
            if fault == "bundle":
                path = Path(argv[-1]) / "OK Player.app/Contents/Info.plist"
                path.write_bytes(plistlib.dumps({**plistlib.loads(path.read_bytes()), "OKPSourceSHA": "b" * 40}))
        elif cmd == "codesign":
            assert argv[1:4] == ("--verify", "--deep", "--strict")
            assert Path(argv[-1]).parent.name == "relocated"
            if fault == "signature":
                raise subprocess.CalledProcessError(1, argv)
            calls.append("signature")
        elif Path(cmd).resolve() == encoder.resolve():
            if "-version" in argv:
                return subprocess.CompletedProcess(argv, 0, stdout="pinned ffmpeg")
            if argv[-1] == "-":
                return subprocess.CompletedProcess(argv, 0, stdout=b"\xff\xd8jpeg", stderr=b"Duration: 00:00:30.00, ")
            Path(argv[-1]).write_bytes(b"synthetic")
        else:
            assert Path(cmd).parts[-5:] == ("relocated", "OK Player.app", "Contents", "MacOS", "ok-player")
            assert calls[0] == "signature"
            args = dict(arg.split("=", 1) for arg in argv[1:])
            assert args["--verify-zip-source"] == SHA
            name = Path(args["--verify-scenario"]).stem
            theme = args["--verify-appearance"]
            out = Path(args["--verify-output"])
            profile = Path(args["--verify-profile"])
            video = Path(args["--verify-fixture"])
            env = kwargs["env"]
            assert profile.is_dir() and profile not in profiles and not profile.stat().st_mode & 0o077
            assert env["HOME"] == env["CFFIXED_USER_HOME"] != os.environ.get("HOME")
            assert Path(env["HOME"]) == profile.parent / "home"
            assert out == profile.parent / "evidence" and video.parent == profile.parent / "media"
            assert Path(args["--verify-scenario"]) == profile.parent / f"{name}.json"
            assert Path(env["TMPDIR"]) == profile.parents[2]
            assert Path(cmd).parents[4].resolve() == profile.parents[1]
            assert json.loads(Path(args["--verify-scenario"]).read_text())["id"] == name
            assert not any(out.iterdir()) and not any(Path(env["HOME"]).iterdir())
            if name != "unified-shelf":
                assert not any(profile.iterdir())
            assert "OKP_SCENE_REFERENCE" not in env and "DYLD_INSERT_LIBRARIES" not in env
            assert Path(shutil.which("ffmpeg", path=env["PATH"])).resolve() == encoder.resolve()
            profiles.append(profile)
            calls.append(theme)
            if name == "unified-shelf":
                history = json.loads((profile / "data/history.json").read_text())["files"]
                assert len(history) == 20 and all(Path(k).is_file() for k in history)
            if name in {"unified-copies", "unified-series", "unified-libraries", "jellyfin-history",
                        "unified-jellyfin-tools"}:
                assert video.name == "Midnight.mp4"
                if fault != "no-requests" or theme != "dark":
                    exercise_loopback(name, video, int(env["OKP_VERIFY_JELLYFIN_PORT"]))
            else:
                assert "OKP_VERIFY_JELLYFIN_PORT" not in env and video.name == "movie.mov"
                assert verifier.digest(video) == fixture_sha
            issue = fault if theme == "dark" else None
            if issue == "missing":
                return subprocess.CompletedProcess(argv, 0)
            failed = issue == "assertion"
            captures = []
            if name != "unified-finder" and issue != "absent":
                png = snapshot_png(8, 6) if issue == "1x" else snapshot_png(16, 12)
                if issue == "invalid":
                    png = b"snapshot"
                if issue == "truncated":
                    png = png[:-1]
                (out / "example.png").write_bytes(png)
                captures.append({
                    "name": "example", "capture": "app_content_2x", "render_scale": 1 if issue == "scale" else 2,
                    "window_bounds_points": {"width": 8, "height": 6}, "png_pixels": [16, 12],
                    "png_sha256": hashlib.sha256(png).hexdigest(),
                })
                if issue == "unmeasured":
                    del captures[0]["window_bounds_points"]
                if issue == "alias":
                    captures.append(dict(captures[0]))
                if issue == "replaced":
                    captures[0]["png_sha256"] = hashlib.sha256(snapshot_png(8, 6)).hexdigest()
                if issue == "wrong-pixels":
                    captures[0]["png_pixels"] = [8, 6]
                if issue == "wrong-bounds":
                    captures[0]["window_bounds_points"]["width"] = 16
                if issue == "bad-crc":
                    png = png[:32] + bytes([png[32] ^ 1]) + png[33:]
                    (out / "example.png").write_bytes(png)
                    captures[0]["png_sha256"] = hashlib.sha256(png).hexdigest()
                if issue == "orphan":
                    (out / "unreported.png").write_bytes(png)
                if issue == "panel":
                    panel = snapshot_png(9, 5)
                    (out / "panel.png").write_bytes(panel)
                    captures.append({
                        "name": "panel", "capture": "app_composite_2x", "render_scale": 2,
                        "window_bounds_points": {"width": 4.25, "height": 2.5}, "png_pixels": [9, 5],
                        "png_sha256": hashlib.sha256(panel).hexdigest(),
                    })
            if name == "unified-jellyfin-tools":
                captures.append({"name": "jellyfin-trickplay", "first_ms": 10, "same_sheet_ms": 5, "cached_ms": 0})
            interaction = {"name": UNIFIED_INTERACTIONS[name]}
            if name == "unified-finder" and issue != "not-closed":
                interaction["window_closed_at_eof"] = True
            (out / "app-result.json").write_text(json.dumps({
                "status": "failed" if failed else "passed", "source_sha": "b" * 40 if issue == "sha" else SHA,
                "control": "none", "appearance": "light" if issue == "theme" else theme,
                "window_backing_scale": 3 if issue == "backing" else (1 if theme == "light" else 2),
                "checkpoints": captures, "verified_zip_scenario": "other" if issue == "different" else name,
                "interaction_checks": [] if issue == "incomplete" else [interaction],
                "assertion_failures": ["failure"] if failed else [],
            }))
            return subprocess.CompletedProcess(argv, int(failed))
        return subprocess.CompletedProcess(argv, 0)

    with patch.object(verifier.platform, "system", return_value="Darwin"), \
            patch.object(verifier.platform, "machine", return_value="arm64"), \
            patch.object(verifier.subprocess, "run", side_effect=run):
        code = verifier.main()
    assert not any(p.exists() for p in profiles)
    return code, calls


class UnifiedRoutingTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.build = self.root / "build"
        make_fake_build_dir(self.build)
        self.archive = self.build / "ok-player-macos-arm64.zip"
        with zipfile.ZipFile(self.archive, "w") as archive:
            archive.writestr("OK Player.app/Contents/MacOS/ok-player", b"application")
            archive.writestr("OK Player.app/Contents/Info.plist", plistlib.dumps({
                "CFBundleIdentifier": "uk.oklabs.ok-player", "CFBundleExecutable": "ok-player",
                "OKPUpdateSigningMode": "ad-hoc", "OKPPackageKind": "ZIP preview", "OKPSourceSHA": SHA,
                "OKPSourceRevision": "test", "CFBundleShortVersionString": "1", "CFBundleVersion": "1.0",
            }))
        self.zip_digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        (self.build / "SHA256SUMS.txt").write_text(f"{self.zip_digest}  {self.archive.name}\n")
        self.encoder = self.root / "encoder"
        self.encoder.write_bytes(b"pinned")
        self.encoder.chmod(0o700)
        environment = patch.dict(os.environ, OKP_VERIFY_FFMPEG=str(self.encoder), OKP_SCENE_REFERENCE="do not use")
        environment.start()
        self.addCleanup(environment.stop)

    def verify(self, name, fault):
        out = self.root / (name + "-" + str(fault))
        argv = ["verify", name, "--source-sha", SHA, "--zip", str(self.archive), "--output", str(out)]
        with patch.object(sys, "argv", argv), redirect_stdout(io.StringIO()):
            code, calls = run_unified_case(fault)
        return code, calls, json.loads((out / "result.json").read_text())

    def test_all_ten_tasks_reach_the_relocated_executable_and_keep_both_verdicts(self):
        names = set(UNIFIED_INTERACTIONS)
        discovered = [t.scenario for t in shards_mod.discover_tasks() if t.scenario in names]
        self.assertEqual(sorted(names), sorted(discovered))
        for name in sorted(names):
            with self.subTest(name=name):
                code, calls, result = self.verify(name, None)
                self.assertEqual(calls, ["signature", "light", "dark"])
                self.assertEqual(code, 0, result)
                self.assertEqual([a["appearance"] for a in result["appearances"]], ["light", "dark"])
                self.assertEqual([a["status"] for a in result["appearances"]], ["passed", "passed"])
                self.assertEqual(result["app_zip_sha256"], self.zip_digest)
                self.assertEqual(result["bundle_source_sha"], SHA)
                self.assertEqual(result["status"], "passed")
                if name == "unified-jellyfin-tools":
                    for theme in result["appearances"]:
                        self.assertEqual(theme["interaction_checks"][-1]["name"], "jellyfin-trickplay")
                        self.assertEqual(len(theme["checkpoints"]), 1)

    def test_measures_each_surface_independently_of_the_screen(self):
        code, _, result = self.verify("unified-folders", "panel")
        self.assertEqual(code, 0, result)
        light, dark = result["appearances"]
        self.assertEqual([light["window_backing_scale"], dark["window_backing_scale"]], [1, 2])
        self.assertEqual(light["checkpoints"][0]["png_pixels"], [16, 12])
        self.assertEqual(dark["checkpoints"][1]["png_pixels"], [9, 5])
        self.assertEqual(dark["checkpoints"][1]["png"], "dark/panel.png")

    def test_finder_requires_the_native_eof_interaction_without_a_capture(self):
        code, _, result = self.verify("unified-finder", "not-closed")
        self.assertEqual(code, 2)
        self.assertEqual([run["status"] for run in result["appearances"]], ["passed", "error"])

    def test_passing_app_cannot_hide_a_failed_loopback_verdict(self):
        code, _, result = self.verify("jellyfin-history", "no-requests")
        self.assertEqual(code, 2)
        self.assertEqual([a["status"] for a in result["appearances"]], ["passed", "error"])
        self.assertIn("loopback", result["appearances"][1]["error"])

    def test_standalone_preview_preflight_still_rejects_the_regular_app(self):
        app = self.root / "OK Player.app"
        (app / "Contents/MacOS").mkdir(parents=True)
        (app / "Contents/MacOS/ok-player").write_bytes(b"application")
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "uk.oklabs.ok-player", "CFBundleExecutable": "ok-player",
        }))
        with self.assertRaises(ValueError):
            runpy.run_path(str(ROOT / "scripts/verify-macos-unified.py"))["preflight"](app)
        with self.assertRaises(SystemExit):
            runpy.run_path(str(ROOT / "scripts/verify-jellyfin-history.py"))["preview_executable"](app)

    def test_unified_requires_a_zip_and_full_source_even_for_direct_invocations(self):
        for i, flags in enumerate((["--app", "app", "--source-sha", SHA],
                                   ["--zip", str(self.archive), "--source-sha", SHA[:8]])):
            out = self.root / str(i)
            argv = ["verify", "unified-finder", "--output", str(out), *flags]
            with patch.object(sys, "argv", argv), redirect_stdout(io.StringIO()):
                code, calls = run_unified_case()
            self.assertEqual((code, calls), (2, []))
            self.assertEqual(json.loads((out / "result.json").read_text())["status"], "error")

    def test_rejects_bad_bundle_or_native_evidence(self):
        for fault in ("bundle", "signature", "scale", "theme", "sha", "missing", "incomplete", "different",
                      "backing", "absent", "invalid", "truncated", "1x", "unmeasured", "alias", "replaced",
                      "wrong-pixels", "wrong-bounds", "bad-crc", "orphan"):
            with self.subTest(fault=fault):
                code, calls, result = self.verify("unified-shelf", fault)
                self.assertEqual(code, 2)
                self.assertEqual(result["status"], "error")
                if fault in {"bundle", "signature"}:
                    self.assertNotIn("light", calls)

    def test_shard_and_aggregate_require_passing_native_evidence(self):
        scenarios = ["unified-shelf", "jellyfin-history"]
        repo = make_fake_repo(self.root / "plan", scenarios, {})
        for name in scenarios:
            scenario = Path("macos/verification") / (name + ".json")
            shutil.copyfile(ROOT / scenario, repo / scenario)
        runner = self.root / "verifier"
        runner.write_text("#!/usr/bin/env python3\nimport runpy, os\n"
                          f"run = runpy.run_path({str(Path(__file__).resolve())!r})['run_unified_case']\n"
                          "raise SystemExit(run(os.environ.get('TEST_APP_FAULT'))[0])\n")
        runner.chmod(0o700)
        for fault, expected in (("", 0), ("assertion", 1)):
            with self.subTest(fault=fault), patch.dict(os.environ, TEST_APP_FAULT=fault), redirect_stdout(io.StringIO()):
                shards = self.root / ("shards-" + fault)
                common = ["--root", str(repo), "--source-sha", SHA]
                code = shards_mod.main(["run-shard", *common, "--shard", "1", "--total", "1",
                                        "--zip", str(self.archive), "--output", str(shards),
                                        "--verifier", str(runner), "--error-retries", "0"])
                self.assertEqual(code, expected)
                for part in UNIT_STAGES:
                    make_unit_evidence(shards, part)
                verdict = json.loads((shards / "verify/unified-shelf/result.json").read_text())
                self.assertEqual(verdict["status"], "failed" if fault else "passed")
                self.assertEqual(verdict["appearances"][1]["checkpoints"][0]["png"], "dark/example.png")
                args = ["aggregate", *common, "--expected-shards", "1", "--build-dir", str(self.build),
                        "--shards-dir", str(shards), "--verify-result", "success", "--output"]
                self.assertEqual(shards_mod.main([*args, str(self.root / ("merged-" + fault))]), expected)
                if not fault:
                    dark = shards / "verify/unified-shelf/dark"
                    for path in (self.archive, self.build / "source-sha.txt", dark / "example.png", dark / "app-result.json",
                                 shards / "verify/jellyfin-history/dark/fixture-result.json"):
                        original = path.read_bytes()
                        if path.name == "app-result.json":
                            path.unlink()
                        else:
                            path.write_bytes(original + b"changed")
                        self.assertEqual(shards_mod.main([*args, str(self.root / ("corrupt-" + path.name))]), 1)
                        path.write_bytes(original)
                    meta = shards / "shard-meta/shard-1.json"
                    original = meta.read_bytes()
                    meta.write_text(json.dumps({**json.loads(original), "source_sha": "b" * 40}))
                    self.assertEqual(shards_mod.main([*args, str(self.root / "foreign-shard")]), 1)
                    meta.write_bytes(original)
                    original_png = self.root / "outside.png"
                    image = dark / "example.png"
                    image.rename(original_png)
                    image.symlink_to(original_png)
                    self.assertEqual(shards_mod.main([*args, str(self.root / "linked-png")]), 1)
                    image.unlink()
                    original_png.rename(image)
                    report = json.loads((dark / "app-result.json").read_text())
                    # Both JSON reports agree on the forged 2x claim and digest. Only the PNG disagrees.
                    small = snapshot_png(8, 6)
                    (dark / "example.png").write_bytes(small)
                    for record in (report, verdict["appearances"][1]):
                        record["checkpoints"][0]["png_sha256"] = hashlib.sha256(small).hexdigest()
                    (dark.parent / "result.json").write_text(json.dumps(verdict))
                    (dark / "app-result.json").write_text(json.dumps(report))
                    self.assertEqual(shards_mod.main([*args, str(self.root / "wrong-scale")]), 1)


class PlanCliTests(unittest.TestCase):
    def run_cli(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            capture_output=True, text=True,
        )

    def test_plan_cli_modes(self):
        with tempfile.TemporaryDirectory() as scratch:
            out_matrix = Path(scratch, "matrix.out")
            res = self.run_cli("plan", "--shards", "5", "--run-smoke", "true",
                               "--ref-name", "mac-ci/pr-42", "--github-output", str(out_matrix))
            self.assertEqual(res.returncode, 0, res.stderr)
            kv = dict(line.split("=", 1) for line in out_matrix.read_text().splitlines())
            self.assertEqual(kv["run_verify"], "true")
            self.assertEqual(kv["mode"], "matrix")
            self.assertEqual(kv["shard_count"], "5")
            self.assertEqual(json.loads(kv["matrix"]), {
                "include": [{"shard": i, "total": 5} for i in range(1, 6)]
            })

            out_single = Path(scratch, "single.out")
            res = self.run_cli("plan", "--shards", "5", "--run-smoke", "true",
                               "--ref-name", "mac-ci/verify/subtitle-lift/negative-abc123",
                               "--github-output", str(out_single))
            self.assertEqual(res.returncode, 0, res.stderr)
            kv = dict(line.split("=", 1) for line in out_single.read_text().splitlines())
            self.assertEqual(kv["run_verify"], "true")
            self.assertEqual(kv["mode"], "single")
            self.assertEqual(kv["shard_count"], "1")
            self.assertEqual(json.loads(kv["matrix"]), {"include": [{"shard": 1, "total": 1}]})

            out_skip = Path(scratch, "skip.out")
            res = self.run_cli("plan", "--shards", "5", "--run-smoke", "false",
                               "--ref-name", "main", "--github-output", str(out_skip))
            self.assertEqual(res.returncode, 0, res.stderr)
            kv = dict(line.split("=", 1) for line in out_skip.read_text().splitlines())
            self.assertEqual(kv["run_verify"], "false")
            self.assertEqual(kv["mode"], "skip")
            self.assertEqual(kv["shard_count"], "0")


class ExecutionAndAggregationTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory(prefix="okp-shard-test-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        self.repo = make_fake_repo(
            self.root / "repo",
            scenarios=["alpha", "beta", "feedback-dialog", "updates-status"],
            controls={"alpha": "ctrl_a", "beta": "ctrl_b", "updates-status": "bad_manifest_signature"},
        )
        self.build_dir = self.root / "build-artifact"
        self.zip_digest = make_fake_build_dir(self.build_dir, SHA)
        self.archive = self.build_dir / "ok-player-macos-arm64.zip"

    def run_all_shards(self, total=3, fail_tasks=()):
        verifier = make_fake_verifier(self.root / "fake-verify", fail_tasks=fail_tasks)
        shards_dir = self.root / "shards"
        codes = []
        for idx in range(1, total + 1):
            shard_out = shards_dir / f"macos-verify-shard-{idx}-{SHA}-1"
            code = shards_mod.main([
                "run-shard",
                "--root", str(self.repo),
                "--shard", str(idx),
                "--total", str(total),
                "--source-sha", SHA,
                "--zip", str(self.archive),
                "--output", str(shard_out),
                "--verifier", str(verifier),
            ])
            codes.append(code)
        make_all_unit_evidence(shards_dir)
        return shards_dir, codes

    def test_sharded_run_and_aggregate_produces_complete_evidence_layout(self):
        shards_dir, codes = self.run_all_shards(total=3)
        self.assertEqual(codes, [0, 0, 0])

        merged = self.root / "merged"
        summary = self.root / "summary.md"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--summary", str(summary),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 0)

        # Build receipt files remain at artifact root.
        self.assertTrue((merged / "ok-player-macos-arm64.zip").is_file())
        self.assertIn(self.zip_digest, (merged / "SHA256SUMS.txt").read_text())
        self.assertTrue((merged / "snapshots" / "window-light.png").is_file())
        self.assertEqual((merged / "unit-tests" / "swift.log").read_text(), "log of swift\n")
        self.assertEqual({path.stem for path in (merged / "unit-tests").iterdir()},
                         {stage for stages in UNIT_STAGES.values() for stage in stages})

        # Every positive and negative task has result.json, screenshots, and per-scenario logs.
        expected_dirs = [
            "alpha", "alpha-negative", "beta", "beta-negative",
            "feedback-dialog", "updates-status", "updates-status-negative",
        ]
        self.assertEqual(sorted(p.name for p in (merged / "verify").iterdir()), expected_dirs)
        for name in expected_dirs:
            self.assertTrue((merged / "verify" / name / "result.json").is_file(), name)
            self.assertTrue((merged / "verify" / name / "verify.log").is_file(), name)
            self.assertTrue((merged / "verify" / name / "light" / "checkpoint.png").is_file(), name)
            self.assertTrue((merged / "verify" / name / "dark" / "app.log").is_file(), name)

        # Per-shard manifests and summary exist.
        self.assertEqual(
            sorted(p.name for p in (merged / "verify-shards").iterdir()),
            ["shard-1.json", "shard-2.json", "shard-3.json"],
        )
        self.assertTrue((merged / "verify-summary.txt").is_file())
        md = summary.read_text(encoding="utf-8")
        self.assertIn(self.zip_digest, md)
        self.assertIn("Verification shards", md)

    def test_aggregate_fails_when_a_scenario_output_is_dropped(self):
        shards_dir, codes = self.run_all_shards(total=3)
        self.assertEqual(codes, [0, 0, 0])
        # Drop one scenario from whichever shard ran it.
        dropped = False
        for shard_dir in shards_dir.iterdir():
            target = shard_dir / "verify" / "beta-negative"
            if target.is_dir():
                shutil.rmtree(target)
                dropped = True
        self.assertTrue(dropped)

        merged = self.root / "merged-dropped"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 1)
        self.assertIn("Missing verdict file verify/beta-negative/result.json",
                      (merged / "verify-summary.txt").read_text())

    def test_aggregate_fails_when_a_scenario_is_duplicated_across_shards(self):
        shards_dir, codes = self.run_all_shards(total=3)
        self.assertEqual(codes, [0, 0, 0])
        dirs = sorted(shards_dir.iterdir())
        source_dir = next((d / "verify" / "alpha") for d in dirs if (d / "verify" / "alpha").is_dir())
        other_shard = next(d for d in dirs if not (d / "verify" / "alpha").is_dir())
        shutil.copytree(source_dir, other_shard / "verify" / "alpha")

        merged = self.root / "merged-dup"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 1)
        self.assertIn("Duplicate scenario output 'alpha'", (merged / "verify-summary.txt").read_text())

    def test_aggregate_fails_if_a_shard_fails_or_is_missing(self):
        shards_dir, codes = self.run_all_shards(total=3, fail_tasks=("beta",))
        self.assertIn(1, codes)

        merged = self.root / "merged-fail"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "failure",
        ])
        self.assertEqual(code, 1)
        # Failing scenario evidence is still preserved for diagnosis.
        self.assertTrue((merged / "verify" / "beta" / "result.json").is_file())
        self.assertTrue((merged / "verify" / "beta" / "verify.log").is_file())

        # Remove shard 2 entirely to simulate a crashed runner.
        shutil.rmtree(shards_dir / f"macos-verify-shard-2-{SHA}-1")
        merged_missing = self.root / "merged-missing-shard"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged_missing),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 1)
        self.assertIn("Missing shard manifest(s): 2", (merged_missing / "verify-summary.txt").read_text())

    def test_single_mode_preserves_hosted_verify_layout_and_negative_exit(self):
        verifier = make_fake_verifier(self.root / "fake-verify-single")
        shards_dir = self.root / "single-shards"
        shard_out = shards_dir / f"macos-verify-shard-1-{SHA}-1"
        code = shards_mod.main([
            "run-shard",
            "--root", str(self.repo),
            "--shard", "1",
            "--total", "1",
            "--source-sha", SHA,
            "--zip", str(self.archive),
            "--output", str(shard_out),
            "--ref-name", "mac-ci/verify/alpha/negative-deadbeef",
            "--verifier", str(verifier),
        ])
        self.assertEqual(code, 1)

        merged = self.root / "merged-single"
        agg_code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "single",
            "--expected-shards", "1",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "failure",
        ])
        self.assertEqual(agg_code, 1)
        verdict = json.loads((merged / "verify" / "result.json").read_text())
        self.assertEqual(verdict["scenario"], "alpha")
        self.assertEqual(verdict["status"], "failed")
        self.assertTrue((merged / "ok-player-macos-arm64.zip").is_file())

    def test_single_mode_repeats_on_one_build_and_keeps_the_hosted_layout(self):
        task = shards_mod.parse_single_ref("mac-ci/verify/alpha/repeat-3/deadbeef")
        self.assertEqual((task.scenario, task.negative_control, task.repeats), ("alpha", False, 3))
        self.assertEqual(shards_mod.parse_single_ref("mac-ci/verify/alpha/negative-x").repeats, 1)
        base = f"-from-{'a' * 40}"
        self.assertEqual(shards_mod.parse_single_ref(f"mac-ci/verify/alpha/repeat-3{base}"),
                         shards_mod.parse_single_ref("mac-ci/verify/alpha/repeat-3"))
        self.assertEqual(shards_mod.parse_single_ref(f"mac-ci/verify/alpha{base}").scenario, "alpha")
        for bad in ("repeat-0", "repeat-11", "repeat-x"):
            with self.assertRaises(ValueError):
                shards_mod.parse_single_ref(f"mac-ci/verify/alpha/{bad}/deadbeef")

        verifier = make_fake_verifier(self.root / "fake-verify-repeat")
        shard_out = self.root / "repeat-shards" / f"macos-verify-shard-1-{SHA}-1"
        code = shards_mod.main([
            "run-shard",
            "--root", str(self.repo),
            "--shard", "1",
            "--total", "1",
            "--source-sha", SHA,
            "--zip", str(self.archive),
            "--output", str(shard_out),
            "--ref-name", "mac-ci/verify/alpha/repeat-3/deadbeef",
            "--verifier", str(verifier),
        ])
        self.assertEqual(code, 0)
        self.assertTrue((shard_out / "verify" / "result.json").is_file())
        for repeat in (2, 3):
            self.assertTrue((shard_out / "verify" / "repeats" / str(repeat) / "result.json").is_file())
        manifest = json.loads((shard_out / "shard-meta" / "shard-1.json").read_text())
        results = manifest["tasks"][0]["repeat_results"]
        self.assertEqual([r["repeat"] for r in results], [1, 2, 3])
        self.assertTrue(all(r["actual_exit"] == 0 and r["verdict_status"] == "passed" for r in results))

    def test_aggregate_reports_build_failure_cleanly_when_verify_was_skipped(self):
        merged = self.root / "merged-build-fail"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--output", str(merged),
            "--build-result", "failure",
            "--verify-result", "skipped",
        ])
        self.assertEqual(code, 1)
        summary = (merged / "verify-summary.txt").read_text()
        self.assertIn("Build job did not succeed (result=failure)", summary)
        self.assertNotIn("Missing shard manifest", summary)
        self.assertTrue((merged / "build.log").is_file())

    def test_cancelled_retry_keeps_first_diagnostics_outside_the_verdict(self):
        output = self.root / "cancelled"
        destinations = []

        def run(verifier, task, sha, archive, target, seconds=None):
            if destinations:
                self.assertFalse(target.exists(), "a retry must start clean")
                raise InterruptedError("job cancelled during retry")
            destinations.append(target)
            (target / "light").mkdir(parents=True)
            (target / "light" / "app.log").write_text("last completed step")
            (target / "light" / "fixture-result.json").write_text('{"trickplay_requests": 0}')
            (target / "verify.log").write_text("first failure")
            (target / "result.json").write_text('{"status": "error"}')
            return 2, 3.0, "error"

        with patch.object(shards_mod, "run_verifier_task", side_effect=run):
            with self.assertRaises(InterruptedError):
                shards_mod.main([
                    "run-shard", "--root", str(self.repo), "--shard", "1", "--total", "1",
                    "--source-sha", SHA, "--zip", str(self.archive), "--output", str(output),
                    "--error-retries", "1",
                ])
        saved = output / "shard-meta" / "retries" / destinations[0].name / "1"
        self.assertTrue((saved / "verify.log").is_file())
        self.assertEqual((saved / "verify.log").read_text(), "first failure")
        self.assertEqual((saved / "light" / "app.log").read_text(), "last completed step")
        self.assertEqual(json.loads((saved / "light" / "fixture-result.json").read_text())["trickplay_requests"], 0)
        self.assertEqual(json.loads((saved / "result.json").read_text())["status"], "error")
        self.assertFalse((output / "shard-meta" / "shard-1.json").exists())

    def test_transient_harness_error_retries_once_but_assertion_failure_never_retries(self):
        state_file = self.root / "attempts.json"
        state_file.write_text("{}", encoding="utf-8")
        verifier = self.root / "flaky-verify"
        verifier.write_text(
            f"""#!/usr/bin/env python3
import argparse, json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("scenario")
parser.add_argument("--source-sha", required=True)
parser.add_argument("--zip", required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--negative-control", action="store_true")
args = parser.parse_args()

state_path = Path({str(state_file)!r})
counts = json.loads(state_path.read_text(encoding="utf-8"))
task_id = f"{{args.scenario}}-negative" if args.negative_control else args.scenario
counts[task_id] = counts.get(task_id, 0) + 1
state_path.write_text(json.dumps(counts), encoding="utf-8")
args.output.mkdir(parents=True, exist_ok=True)

if task_id == "alpha" and counts[task_id] == 1:
    status, code = "error", 2
elif task_id == "beta":
    # Persistent assertion failure (exit 1) must NEVER be retried.
    status, code = "failed", 1
elif task_id == "feedback-dialog":
    # Persistent harness error (exit 2 twice) must fail the shard.
    status, code = "error", 2
elif args.negative_control and args.scenario != "updates-status":
    status, code = "failed", 1
else:
    status, code = "passed", 0

(args.output / "result.json").write_text(json.dumps({{
    "schema_version": 1, "scenario": args.scenario,
    "source_sha": args.source_sha, "status": status,
}}), encoding="utf-8")
print(f"{{status}}: attempt {{counts[task_id]}}")
raise SystemExit(code)
""",
            encoding="utf-8",
        )
        verifier.chmod(verifier.stat().st_mode | stat.S_IXUSR)

        shard_out = self.root / "retry-shard"
        code = shards_mod.main([
            "run-shard",
            "--root", str(self.repo),
            "--shard", "1",
            "--total", "1",
            "--source-sha", SHA,
            "--zip", str(self.archive),
            "--output", str(shard_out),
            "--verifier", str(verifier),
            "--error-retries", "1",
        ])
        self.assertEqual(code, 1)
        counts = json.loads(state_file.read_text(encoding="utf-8"))
        self.assertEqual(counts["alpha"], 2, "transient exit-2 harness error should retry once")
        self.assertEqual(counts["beta"], 1, "assertion failure (exit 1) must never be retried")
        self.assertEqual(counts["feedback-dialog"], 2, "persistent exit-2 should stop after 1 retry and fail")
        manifest = json.loads((shard_out / "shard-meta" / "shard-1.json").read_text(encoding="utf-8"))
        by_id = {entry["task_id"]: entry for entry in manifest["tasks"]}
        self.assertTrue(by_id["alpha"]["ok"])
        self.assertEqual(by_id["alpha"]["attempts"], 2)
        self.assertTrue((shard_out / "verify" / "alpha" / "verify-attempt-1.log").is_file())
        self.assertTrue((shard_out / "verify" / "alpha" / "result-attempt-1.json").is_file())
        self.assertFalse(by_id["beta"]["ok"])
        self.assertEqual(by_id["beta"]["attempts"], 1)
        self.assertFalse(by_id["feedback-dialog"]["ok"])
        self.assertEqual(by_id["feedback-dialog"]["attempts"], 2)


RECORDED_RUNS = ROOT / "scripts" / "tests" / "mac-ci-bridge-runs.json"


class EarlierJobCauseTests(unittest.TestCase):
    """#1226: the aggregate names why the build or a shard failed before any download."""

    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory(prefix="okp-jobs-test-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        self.recorded = json.loads(RECORDED_RUNS.read_text(encoding="utf-8"))

    def jobs_file(self, case, jobs=None, annotations=None):
        recorded = self.recorded[case]
        path = self.root / f"{case}.json"
        path.write_text(json.dumps({
            "jobs": recorded["jobs"] if jobs is None else jobs,
            "annotations": recorded["annotations"] if annotations is None else annotations,
        }), encoding="utf-8")
        return path

    def classify(self, case, **kwargs):
        summary = self.root / f"{case}-summary.md"
        output = self.root / f"{case}-output.txt"
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            code = shards_mod.main([
                "classify-jobs", "--source-sha", SHA,
                "--jobs-json", str(self.jobs_file(case, **kwargs)),
                "--summary", str(summary), "--github-output", str(output),
            ])
        self.assertEqual(code, 0)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        text = summary.read_text() if summary.exists() else ""
        return values, text, stdout.getvalue()

    def test_build_that_never_got_a_runner_is_named_with_the_capacity_notice(self):
        values, summary, log = self.classify("allocation_with_capacity_annotation")
        self.assertEqual(values, {"cause": "runner_allocation", "runner_allocation": "true"})
        self.assertIn("### Why this run failed", summary)
        self.assertIn("::error::Cause: hosted runner allocation failure: "
                      "'Build Apple Silicon app (GitHub-hosted)' never got a macos-26 runner", log)
        self.assertIn("GitHub noted a macOS arm64 capacity constraint.", summary)

    def test_zero_step_shard_without_an_annotation_is_a_runner_allocation_failure(self):
        values, summary, _ = self.classify("allocation_without_annotation")
        self.assertEqual(values["cause"], "runner_allocation")
        self.assertIn("'Verify relocated ZIP at 2× (shard 3/3)' never got a macos-26 runner "
                      "(no runner was assigned and no step ran)", summary)
        self.assertNotIn("capacity constraint", summary)

    def test_build_failure_is_an_application_failure_not_allocation(self):
        values, summary, _ = self.classify("build_failure")
        self.assertEqual(values, {"cause": "application", "runner_allocation": "false"})
        self.assertIn("Cause: build or test failure in 'Build Apple Silicon app (GitHub-hosted)': "
                      "'Build app' failure.", summary)
        self.assertNotIn("allocation", summary)

    def test_shard_that_failed_while_running_is_a_verification_failure(self):
        values, summary, _ = self.classify("verification_failure_after_steps_ran")
        self.assertEqual(values["cause"], "application")
        self.assertNotIn("allocation", summary)

    def test_failed_receipt_upload_is_an_artifact_upload_failure(self):
        values, summary, _ = self.classify("artifact_upload_failure_after_build_ran")
        self.assertEqual(values, {"cause": "artifact_upload", "runner_allocation": "false"})
        self.assertIn("Cause: artifact upload failed after 'Build Apple Silicon app (GitHub-hosted)' ran", summary)

    def test_jobs_still_queued_are_not_an_allocation_failure_inside_the_run(self):
        # The bridge deadline (#1154) is the bridge's call; inside the run a job that is
        # still queued has not failed, so the aggregate names no cause for it.
        values, summary, log = self.classify("bridge_deadline_while_queued")
        self.assertEqual(values["cause"], "none")
        self.assertEqual(summary, "")
        self.assertIn("No build or verify job failed.", log)

    def test_the_aggregate_job_itself_is_ignored(self):
        recorded = self.recorded["allocation_with_capacity_annotation"]
        aggregate = [dict(job, status="in_progress", conclusion=None) for job in recorded["jobs"]
                     if job["name"] == "Aggregate macOS build and verification"]
        values, _, _ = self.classify("allocation_with_capacity_annotation", jobs=aggregate, annotations={})
        self.assertEqual(values["cause"], "none")

    def test_live_read_saves_jobs_and_annotations_of_zero_step_jobs_only(self):
        recorded = self.recorded["allocation_with_capacity_annotation"]
        bridge = shards_mod.load_bridge()
        reads = []

        class FakeGitHub:
            def __init__(self, repo, token, api):
                self.repo, self.token = repo, token

            def jobs(self, run_id):
                return recorded["jobs"]

            def annotations(self, job_id):
                reads.append(job_id)
                return recorded["annotations"][str(job_id)]

        saved = self.root / "run-jobs.json"
        output = self.root / "live-output.txt"
        with patch.object(bridge, "GitHub", FakeGitHub), \
                patch.object(shards_mod, "load_bridge", return_value=bridge), \
                patch.dict(os.environ, {"GITHUB_TOKEN": "t"}), redirect_stdout(io.StringIO()):
            code = shards_mod.main(["classify-jobs", "--source-sha", SHA, "--repo", "o/r", "--run-id", "1",
                                    "--write-jobs", str(saved), "--github-output", str(output)])
        self.assertEqual(code, 0)
        self.assertEqual(reads, [151975818810])
        self.assertIn("runner_allocation=true", output.read_text())
        jobs, annotations = shards_mod.read_recorded_jobs(saved)
        self.assertEqual(len(jobs), len(recorded["jobs"]))
        self.assertEqual(list(annotations), [151975818810])

    def test_unreadable_jobs_are_a_warning_and_name_no_cause(self):
        bridge = shards_mod.load_bridge()

        class DeniedGitHub:
            def __init__(self, *args):
                pass

            def jobs(self, run_id):
                raise bridge.BridgeError("GitHub GET jobs answered 403")

        output = self.root / "denied-output.txt"
        stdout = io.StringIO()
        with patch.object(bridge, "GitHub", DeniedGitHub), \
                patch.object(shards_mod, "load_bridge", return_value=bridge), redirect_stdout(stdout):
            code = shards_mod.main(["classify-jobs", "--source-sha", SHA, "--repo", "o/r", "--run-id", "1",
                                    "--github-output", str(output)])
        self.assertEqual(code, 0)
        self.assertIn("::warning::could not read this run's jobs", stdout.getvalue())
        self.assertIn("runner_allocation=false", output.read_text())

    def test_aggregate_lists_the_allocation_cause_before_the_missing_receipt(self):
        merged = self.root / "merged"
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            code = shards_mod.main([
                "aggregate", "--mode", "", "--source-sha", SHA,
                "--build-dir", str(self.root / "absent-build"),
                "--shards-dir", str(self.root / "absent-shards"),
                "--output", str(merged),
                "--build-result", "cancelled", "--verify-result", "skipped",
                "--jobs-json", str(self.jobs_file("allocation_with_capacity_annotation")),
            ])
        self.assertEqual(code, 1)
        errors = [line for line in stdout.getvalue().splitlines() if line.startswith("::error::")]
        self.assertTrue(errors[0].startswith("::error::Cause: hosted runner allocation failure: "
                                             "'Build Apple Silicon app (GitHub-hosted)'"), errors)
        self.assertIn("::error::Build job did not succeed (result=cancelled)", errors)
        self.assertIn("Cause: hosted runner allocation failure", (merged / "verify-summary.txt").read_text())

    def test_aggregate_without_a_jobs_file_behaves_as_before(self):
        merged = self.root / "merged-plain"
        with redirect_stdout(io.StringIO()):
            code = shards_mod.main([
                "aggregate", "--mode", "", "--source-sha", SHA, "--output", str(merged),
                "--build-result", "cancelled", "--verify-result", "skipped",
                "--jobs-json", str(self.root / "never-written.json"),
            ])
        self.assertEqual(code, 1)
        self.assertNotIn("Cause:", (merged / "verify-summary.txt").read_text())


ACTIONS = ROOT / ".github/actions"
TAKEOVER = ACTIONS / "verify-macos-part/action.yml"
WORKFLOW = ROOT / ".github/workflows/macos-player-preview.yml"


GHOST_SECONDS = shards_mod.GHOST_SECONDS


class FakeRun:
    """GitHub's side of one run: its jobs, and artifacts whose names exist only once."""

    def __init__(self):
        self.lock, self.names, self.contents, self.jobs = threading.Lock(), [], {}, []
        self.taken = set()  # names an unfinished upload keeps: refused, and in no list
        self.fault = lambda name: None  # "refused", "unfinished" or "answer lost"
        run = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path.startswith("/zip/"):
                    buffer = io.BytesIO()
                    with zipfile.ZipFile(buffer, "w") as bundle:
                        bundle.writestr("claim.json", run.contents[self.path.removeprefix("/zip/")])
                    self.reply(buffer.getvalue())
                    return
                with run.lock:
                    body = {"artifacts": [{"name": name, "expired": False, "archive_download_url": f"{run.url}/zip/{name}"}
                                          for name in run.names]} \
                        if "/artifacts" in self.path else {"jobs": run.jobs}
                self.reply(json.dumps(body).encode())

            def reply(self, data):
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *args):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, args=(0.02,), daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def upload(self, name, path):
        with self.lock:
            fault = self.fault(name)
            if fault == "refused" or name in self.taken or name in self.names:
                return "failure"  # 409 for a name that exists, 403 or a timeout otherwise
            if fault == "unfinished":
                self.taken.add(name)
                return "failure"
            self.names.append(name)
            path = Path(path)
            self.contents[name] = path.read_text() if path.is_file() else path
            return "failure" if fault == "answer lost" else "success"


@functools.lru_cache
def parsed(path):
    import yaml
    return yaml.safe_load(path.read_text())


class HostedMac:
    """Runs the steps that share the work, of the workflow and of its actions, as GitHub's runner would."""

    def __init__(self, test, worker, attempt=1):
        self.inputs, self.owned, self.ran = {}, None, []
        self.test, self.hosted, self.worker, self.attempt = test, test.hosted, worker, attempt
        self.temp = Path(tempfile.mkdtemp(dir=test.root, prefix=f"mac-{worker}-"))
        shutil.copytree(test.build_dir, self.temp / "build-artifact")
        self.job_env, self.before_claim, self.dies_in_part = {}, lambda: None, False

    def value(self, expression, state):
        def lookup(match):
            step, kind, key = match["step"], match["kind"], match["key"]
            found = state.get(step, {"outcome": "skipped", "outputs": {}})
            return repr(found["outcome"] if kind == "outcome" else found["outputs"].get(key, ""))

        text = re.sub(r"steps\.(?P<step>\w+)\.(?P<kind>outcome|outputs)(?:\.(?P<key>\w+))?", lookup, expression)
        text = re.sub(r"inputs\.(\w+)", lambda m: repr(str(self.inputs[m[1]])), text)
        text = text.replace("runner.temp", repr(str(self.temp))).replace("always()", "True")
        text = text.replace("github.token", "'t'").replace("matrix.helper", repr(self.worker))
        return eval(text.replace("&&", " and ").replace("||", " or "), {"__builtins__": {}})

    def fill(self, text, state):
        return re.sub(r"\$\{\{(.*?)\}\}", lambda m: str(self.value(m[1].strip(), state)), str(text))

    def python(self, run, env):
        """The step's command with the arguments it has in the action, in this process for speed."""
        setup, command = run.split("python3 scripts/verify-macos-shards.py ")
        self.test.assertIn(setup.strip(), ("", "set -Eeuo pipefail"))
        argv = [string.Template(word).substitute(env) for word in shlex.split(command.replace("\\\n", " "))]
        argv += {"run-shard": ["--root", str(self.test.repo)], "unit-result": [],
                 "run-unit": ["--script", str(self.test.unit_script)]}.get(argv[0], [
                     "--repo", "o/r", "--run-id", "7", "--attempt", str(self.attempt), "--api", self.hosted.url])
        return shards_mod.main(argv)

    def take_a_part(self):
        """One use of the action; the part it ran, or None."""
        self.owned = None
        self.action("verify-macos-part", {"total": self.test.total, "worker": self.worker, "token": "t"})
        return self.owned

    def take_units(self, part):
        """The steps of the workflow for one part of the unit tests; the part, or None."""
        job = parsed(WORKFLOW)["jobs"]["helpers" if self.worker else "build"]
        steps = [step for step in job["steps"] if f"unit_{part}" in f"{step.get('id')} {step.get('if')}"]
        self.owned = None
        self.play(steps, {"plan": {"outcome": "success", "outputs": {"shard_count": str(self.test.total)}},
                          "work": {"outcome": "success", "outputs": {"open": "true"}}})
        return self.owned

    def action(self, name, inputs):
        """One use of a local action; its outputs."""
        definition = parsed(ACTIONS / name / "action.yml")
        self.test.assertLessEqual(set(inputs), set(definition["inputs"]))
        outer = self.inputs
        self.inputs = {**{key: item.get("default", "") for key, item in definition["inputs"].items()}, **inputs}
        try:
            state = self.play(definition["runs"]["steps"], {})
            return {key: self.fill(item["value"], state) for key, item in definition.get("outputs", {}).items()}
        finally:
            self.inputs = outer

    def play(self, steps, state):
        for index, step in enumerate(steps):
            sid = step.get("id", f"step-{index}")
            if "if" in step and not self.value(step["if"], state):
                continue
            outputs = {}
            self.ran.append(step.get("name"))
            if step.get("uses", "").startswith("./.github/actions/"):
                name = Path(step["uses"]).name
                outputs = self.action(name, {key: self.fill(item, state) for key, item in step["with"].items()})
                if name == "claim-macos-part":
                    self.owned = outputs["part"] or None
                outcome = "success"
            elif "uses" in step:
                if sid.startswith("claim"):
                    self.before_claim()
                name = self.fill(step["with"]["name"], state)
                self.test.assertTrue(name)
                outcome = self.hosted.upload(name, self.fill(step["with"]["path"], state))
            elif sid == "verify" and self.dies_in_part:
                raise ConnectionAbortedError("the hosted runner lost communication with the server")
            else:
                output, job_env = self.temp / "output", self.temp / "env"
                output.write_text("")
                job_env.write_text("")
                env = {**os.environ, **{k: self.fill(v, state) for k, v in step.get("env", {}).items()},
                       "PATH": f"{self.test.root / 'bin'}:{os.environ['PATH']}", "RUNNER_TEMP": str(self.temp), "GITHUB_OUTPUT": str(output), "GITHUB_ENV": str(job_env),
                       "SOURCE_SHA": SHA, "GITHUB_REF_NAME": "mac-ci/pr-1", "GITHUB_REPOSITORY": "o/r",
                       "GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": str(self.attempt),
                       "GITHUB_API_URL": self.hosted.url, "PYTHONDONTWRITEBYTECODE": "1"}
                if "verify-macos-shards.py" in step["run"]:
                    code = self.python(step["run"], env)
                    done = subprocess.CompletedProcess([], code, "", "")
                else:
                    done = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=self.test.repo, env=env,
                                          capture_output=True, text=True)
                outcome = "failure" if done.returncode else "success"
                outputs = dict(line.split("=", 1) for line in output.read_text().splitlines())
                self.job_env.update(line.split("=", 1) for line in job_env.read_text().splitlines())
                if done.returncode and not step.get("continue-on-error"):
                    self.test.fail(done.stdout + done.stderr)
            state[sid] = {"outcome": outcome, "outputs": outputs}
        return state

    def work(self, uses=4):
        return [part for part in (self.take_a_part() for _ in range(uses)) if part]


class TakeoverTests(unittest.TestCase):
    """Any Mac can do the whole verification; several share it without doing a part twice."""

    total = 3

    def setUp(self):
        try:
            import yaml  # noqa: F401
        except ImportError:
            self.skipTest("PyYAML is not installed")
        scratch = tempfile.TemporaryDirectory(prefix="okp-takeover-")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.repo = make_fake_repo(self.root / "repo", ["alpha", "beta", "gamma"], {"alpha": "x", "beta": "y"})
        for name, short in (("GHOST_SECONDS", 0.3), ("CLAIM_PAUSES", (0, 0.01, 0.01))):
            wait = patch.object(shards_mod, name, short)
            wait.start()
            self.addCleanup(wait.stop)
        quiet = redirect_stdout(io.StringIO())
        quiet.__enter__()
        self.addCleanup(quiet.__exit__, None, None, None)
        (self.root / "bin").mkdir()
        (self.root / "bin" / "sleep").write_text("#!/bin/sh\n")
        (self.root / "bin" / "sleep").chmod(0o755)
        self.verifier()
        self.build_dir = self.root / "build"
        self.archive = make_fake_build_dir(self.build_dir)[:12]
        self.hosted = FakeRun()
        self.addCleanup(self.hosted.close)
        self.unit_script = self.root / "units.sh"
        self.unit_script.write_text('echo "ran $1"\\n')
        self.finish_units()

    def verifier(self, failing="none"):
        """scripts/verify as make_fake_verifier writes it, in shell: it runs dozens of times."""
        path = self.repo / "scripts" / "verify"
        path.write_text(f"""#!/bin/sh
scenario=$1; shift; control=none
while [ $# -gt 0 ]; do case $1 in --output) out=$2; shift;; --negative-control) control=stub;; esac; shift; done
status=passed; code=0
[ $control = none ] || {{ status=failed; code=1; }}
[ $scenario != {failing} ] || {{ status=error; code=2; }}
mkdir -p "$out"
echo '{{"scenario": "'$scenario'", "source_sha": "{SHA}", "control": "'$control'", "status": "'$status'"}}' > "$out/result.json"
exit $code
""")
        path.chmod(0o755)

    def finish_units(self):
        """The unit tests passed already, as in every test that is about the scenarios."""
        for part in UNIT_STAGES:
            prefix = shards_mod.evidence_prefix(part, "passed", shards_mod.unit_id(SHA, part, self.archive), 1, 1, units=True)
            self.hosted.upload(f"{prefix}-{SHA}-7", make_unit_evidence(self.root / f"unit-evidence-{part}", part))

    def evidence(self):
        return sorted(name for name in self.hosted.names if name.startswith("macos-verify-shard-"))

    def aggregate(self, build_dir=None, archive=""):
        shards = Path(tempfile.mkdtemp(dir=self.root))
        for name in self.evidence() + [name for name in self.hosted.names if name.startswith("macos-unit-tests-")]:
            shutil.copytree(self.hosted.contents[name], shards / name)
        merged = Path(tempfile.mkdtemp(dir=self.root))
        with redirect_stdout(io.StringIO()):
            code = shards_mod.main([
                "aggregate", "--root", str(self.repo), "--mode", "matrix", "--expected-shards", str(self.total),
                "--source-sha", SHA, "--archive", archive, "--build-dir", str(build_dir or self.build_dir), "--shards-dir", str(shards),
                "--output", str(merged)])
        return code, (merged / "verify-summary.txt").read_text()

    def wait(self, jobs, attempt=1, on_sleep=None):
        """(return code, seconds waited) of the aggregate's wait for the other Macs."""
        self.hosted.jobs = jobs
        waited = []

        def sleep(seconds):
            waited.append(seconds)
            if on_sleep:
                on_sleep()

        args = type("Args", (), dict(repo="o/r", api=self.hosted.url, run_id="7", attempt=attempt, total=self.total,
                                     archive=self.archive, source_sha=SHA, minutes=55))
        with redirect_stdout(io.StringIO()):
            return shards_mod.cmd_wait_for_evidence(args, sleep=sleep, clock=lambda: sum(waited)), sum(waited)

    @staticmethod
    def helper(status, number=1):
        return {"name": f"{shards_mod.load_bridge().HELPER_JOB} ({number})", "status": status}

    def test_the_build_mac_alone_does_every_part_when_no_helper_gets_a_mac(self):
        self.assertEqual(HostedMac(self, 0).work(), ["1", "2", "3"])
        self.assertEqual(self.wait([self.helper("queued", 1), self.helper("queued", 2)]), (0, 0),
                         "nobody waits for a Mac that has nothing to do")
        self.assertEqual(self.aggregate()[0], 0)

    def test_two_macs_that_claim_at_the_same_time_never_run_the_same_part(self):
        # Both start at the same end, and neither uploads its claim before both have chosen.
        barrier, macs = threading.Barrier(2), [HostedMac(self, 0), HostedMac(self, 0)]
        taken = [[], []]

        def work(index):
            def meet():
                macs[index].before_claim = lambda: None  # only the first claims have to collide
                barrier.wait(timeout=10)

            macs[index].before_claim = meet
            taken[index] = macs[index].work()

        threads = [threading.Thread(target=work, args=(index,)) for index in (0, 1)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(sorted(taken[0] + taken[1]), ["1", "2", "3"], taken)
        self.assertEqual(len(self.evidence()), 3)
        self.assertEqual(self.aggregate()[0], 0)

    def test_helpers_start_away_from_the_build_mac(self):
        for total in (1, 3, 6):
            orders = [shards_mod.part_order(total, worker) for worker in (0, 1, 2)]
            self.assertTrue(all(sorted(order) == list(range(1, total + 1)) for order in orders))
        self.assertEqual(len({order[0] for order in orders}), 3)

    def test_a_late_mac_sees_that_everything_is_taken_and_does_nothing(self):
        def left():
            output = self.root / "open"
            output.write_text("")
            with redirect_stdout(io.StringIO()), patch.dict(os.environ, {"GITHUB_TOKEN": "t"}):
                shards_mod.main(["open-parts", "--repo", "o/r", "--run-id", "7", "--attempt", "1",
                                 "--api", self.hosted.url, "--total", "3", "--source-sha", SHA,
                                 "--zip", str(self.build_dir / "ok-player-macos-arm64.zip"),
                                 "--github-output", str(output)])
            return output.read_text()

        self.assertEqual(left(), "open=true\n")
        HostedMac(self, 0).work()
        before = list(self.hosted.names)
        self.assertEqual(left(), "open=false\n")
        self.assertEqual(HostedMac(self, 1).work(), [])
        self.assertEqual(self.hosted.names, before)

    def test_a_failed_scenario_in_a_taken_part_fails_the_run_and_the_mac_works_on(self):
        self.verifier("gamma")
        helper = HostedMac(self, 1)
        self.assertEqual(sorted(helper.work()), ["1", "2", "3"])
        self.assertEqual(helper.job_env, {"OKP_SCENARIO_FAILED": "true"})
        self.assertEqual(sum("-failed-" in name for name in self.evidence()), 1)
        code, summary = self.aggregate()
        self.assertEqual(code, 1)
        self.assertIn("Task gamma", summary)

    def test_a_mac_lost_in_the_middle_of_a_part_fails_the_run_without_a_wait(self):
        lost = HostedMac(self, 1)
        lost.dies_in_part = True
        with self.assertRaises(ConnectionAbortedError):
            lost.take_a_part()
        self.assertEqual(HostedMac(self, 0).work(), ["1", "2"])
        self.assertEqual(self.wait([self.helper("completed", 1), self.helper("queued", 2)]), (0, 0))
        code, summary = self.aggregate()
        self.assertEqual(code, 1)
        self.assertIn("Missing shard manifest(s): 3", summary)

    def test_the_aggregate_waits_for_a_part_a_helper_is_still_running(self):
        helper = HostedMac(self, 1)
        running, release = [], threading.Event()
        name = shards_mod.claim_name(3, self.archive, 1, 1, f"{SHA}-7")
        self.hosted.names.append(name)
        self.assertEqual(HostedMac(self, 0).work(), ["1", "2"])

        def finish():
            running.append(1)
            if len(running) == 3 and not release.is_set():
                release.set()
                self.hosted.names.remove(name)
                self.assertEqual(helper.take_a_part(), "3")

        code, waited = self.wait([self.helper("in_progress")], on_sleep=finish)
        self.assertEqual((code, waited), (0, 3 * shards_mod.EVIDENCE_POLL_SECONDS))
        self.assertEqual(self.aggregate()[0], 0)

    def test_a_part_nobody_claimed_waits_for_a_helper_that_can_still_come(self):
        # The build Mac broke down, or only a helper runs again.
        board = shards_mod.PartBoard([], 3, self.archive, 1)
        bridge = shards_mod.load_bridge()
        self.assertTrue(shards_mod.evidence_is_coming(bridge, [self.helper("queued")], board))
        self.assertFalse(shards_mod.evidence_is_coming(bridge, [self.helper("completed")], board))

    def test_a_second_attempt_repeats_only_what_did_not_pass(self):
        self.verifier("gamma")
        HostedMac(self, 0).work()
        failed = next(name for name in self.evidence() if "-failed-" in name)
        self.verifier()
        again = HostedMac(self, 1, attempt=2).work()
        self.assertEqual(again, [failed.split("-")[3]])
        self.assertEqual(self.wait([], attempt=2), (0, 0))
        self.assertEqual(self.aggregate()[0], 0)

    def test_a_rebuilt_app_needs_all_its_evidence_and_the_swift_tests_again(self):
        self.forget_units()
        first = HostedMac(self, 0)
        self.assertEqual([first.take_units(part) for part in (3, 1, 2)], ["3", "1", "2"])
        first.work()
        self.assertEqual(self.aggregate()[0], 0)
        rebuilt = self.root / "rebuilt"
        shutil.copytree(self.build_dir, rebuilt)
        archive = b"another build of the same commit"
        digest = hashlib.sha256(archive).hexdigest()
        (rebuilt / "ok-player-macos-arm64.zip").write_bytes(archive)
        (rebuilt / "SHA256SUMS.txt").write_text(f"{digest}  ok-player-macos-arm64.zip\n")
        code, summary = self.aggregate(rebuilt)
        self.assertEqual(code, 1)
        self.assertIn("Missing shard manifest(s): 1, 2, 3", summary)
        self.assertIn("Unit tests 'Swift' have no result", summary)
        self.assertNotIn("Unit tests 'Rust", summary)
        self.build_dir, self.archive = rebuilt, digest[:12]
        again = HostedMac(self, 0, attempt=2)
        self.assertEqual(again.work(), ["1", "2", "3"])
        self.assertEqual(self.aggregate()[0], 1, "the scenarios do not stand in for the Swift tests")
        self.assertEqual(self.open_parts_at_the_end(attempt=2), 1)
        self.assertEqual([again.take_units(part) for part in (3, 1, 2)], ["3", None, None])
        self.assertEqual(self.open_parts_at_the_end(attempt=2), 0)
        self.assertEqual(self.wait([], attempt=2), (0, 0))
        self.assertEqual(self.aggregate()[0], 0)

    def test_a_part_with_two_results_is_not_decided_by_choosing_one(self):
        HostedMac(self, 0).work()
        first = self.evidence()[0]
        second = first.replace("-g1-", "-g2-")
        self.hosted.upload(second, self.hosted.contents[first])
        self.assertEqual(self.aggregate()[0], 0, "two Macs agree that the part passed")
        self.hosted.names.remove(second)
        self.hosted.upload(second.replace("-passed-", "-failed-"), self.hosted.contents[first])
        code, summary = self.aggregate()
        self.assertEqual(code, 1)
        self.assertIn("Duplicate shard manifest for shard 1", summary)

    def test_a_claim_is_given_up_for_lost_only_after_the_client_would_have(self):
        self.assertGreater(GHOST_SECONDS, 3 * 60)
        real = patch.object(shards_mod, "GHOST_SECONDS", GHOST_SECONDS)
        real.start()
        self.addCleanup(real.stop)
        suffix = f"{SHA}-7"
        names = [f"{shards_mod.evidence_prefix(part, 'passed', self.archive, 1, 1)}-{suffix}" for part in (1, 2)]
        clock = [0.0]

        def choose(tried, appears_at=None):
            def read():
                late = appears_at is not None and clock[0] >= appears_at
                return names + [shards_mod.claim_name(3, self.archive, 1, 1, suffix)] * late

            def sleep(seconds):
                clock[0] += seconds
            clock[0] = 0.0
            return shards_mod.next_part(read, 3, self.archive, 1, 0, tried, sleep=sleep, now=lambda: clock[0])

        self.assertEqual((choose({}), clock[0]), ((3, 1), 0))
        self.assertEqual((choose({3: [1, 0]}), clock[0]), ((3, 2), GHOST_SECONDS))
        # The slow claim of another Mac shows up in the meantime and keeps its owner.
        self.assertIsNone(choose({3: [1, 0]}, appears_at=170))

    def test_a_mac_whose_claim_came_late_leaves_the_part_to_the_later_claim(self):
        late = HostedMac(self, 1)

        def meanwhile():  # its upload hangs, and the build Mac takes the part under the next claim
            late.before_claim = lambda: None
            self.hosted.names.append(shards_mod.claim_name(3, self.archive, 1, 2, f"{SHA}-7"))

        late.before_claim = meanwhile
        self.assertNotEqual(late.take_a_part(), "3")

    def test_a_part_two_macs_took_is_not_done_while_a_helper_works(self):
        HostedMac(self, 0).work()
        claim = shards_mod.claim_name(3, self.archive, 1, 2, f"{SHA}-7")
        self.hosted.names.append(claim)
        passed = next(name for name in self.evidence() if "-shard-3-" in name)

        def fail():
            if len(self.evidence()) == 3:
                self.hosted.upload(passed.replace("-passed-", "-failed-").replace("-g1-", "-g2-"),
                                   self.hosted.contents[passed])

        self.assertEqual(self.wait([self.helper("in_progress")], on_sleep=fail),
                         (0, shards_mod.EVIDENCE_POLL_SECONDS))
        self.assertEqual(self.aggregate()[0], 1)
        # A Mac that is gone brings no second result.
        self.hosted.names.pop()
        self.assertEqual(self.wait([self.helper("completed")]), (0, 0))

    def test_a_stored_claim_whose_answer_was_lost_still_belongs_to_its_mac(self):
        self.hosted.fault = lambda name: "answer lost" if name.startswith("macos-claim-1-") else None
        mac = HostedMac(self, 0)
        self.assertEqual(mac.work(3), ["1", "2", "3"])
        self.assertEqual(self.aggregate()[0], 0)

    def test_broken_claims_cost_no_step(self):
        broken = []

        def fault(name):
            if name.startswith("macos-claim-") and len(broken) < 2:
                broken.append(name)
                return "unfinished"
        self.hosted.fault = fault
        # As many steps as parts: none is spent on a claim that broke.
        self.assertEqual(sorted(HostedMac(self, 0).work(3)), ["1", "2", "3"])
        self.assertEqual(self.aggregate()[0], 0)

    def open_parts_at_the_end(self, attempt=1):
        with redirect_stdout(io.StringIO()):
            return shards_mod.main(["open-parts", "--fail", "--repo", "o/r", "--run-id", "7", "--attempt", str(attempt),
                                    "--api", self.hosted.url, "--total", "3", "--source-sha", SHA,
                                    "--zip", str(self.build_dir / "ok-player-macos-arm64.zip")])

    def test_a_mac_that_leaves_a_part_to_nobody_ends_red(self):
        import yaml
        self.hosted.fault = lambda name: "refused" if name.startswith("macos-claim-2-") else None
        self.assertEqual(HostedMac(self, 0).work(3), ["1", "3"])
        self.assertEqual(self.open_parts_at_the_end(), 1)
        self.hosted.fault = lambda name: None
        self.assertEqual(HostedMac(self, 0).work(1), ["2"])
        self.assertEqual(self.open_parts_at_the_end(), 0)
        jobs = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())["jobs"]
        for job in ("build", "helpers"):
            last = [step for step in jobs[job]["steps"] if "open-parts --fail" in step.get("run", "")]
            self.assertEqual(len(last), 1)
            self.assertNotIn("continue-on-error", last[0])

    def test_an_evidence_upload_that_broke_off_does_not_block_its_repetition(self):
        self.hosted.fault = lambda name: "unfinished" if "-shard-1-" in name and "-u" not in name else None
        mac = HostedMac(self, 0)
        self.assertEqual(mac.work(3), ["1", "2", "3"])
        self.assertEqual(mac.job_env, {})
        self.assertEqual(self.aggregate()[0], 0)

    def test_an_evidence_upload_that_arrived_twice_is_one_result(self):
        for failing, code in (("none", 0), ("gamma", 1)):
            with self.subTest(failing=failing):
                self.verifier(failing)
                self.hosted.names.clear()
                self.finish_units()
                self.hosted.fault = lambda name: "answer lost" if "-shard-" in name and "-u" not in name else None
                HostedMac(self, 0).work(3)
                self.assertEqual(len(self.evidence()), 6)
                result, summary = self.aggregate()
                self.assertEqual(result, code)
                self.assertNotIn("Duplicate", summary)

    def test_the_aggregate_refuses_an_app_this_attempt_did_not_build(self):
        HostedMac(self, 0).work()
        self.assertEqual(self.aggregate(archive=self.archive)[0], 0)
        code, summary = self.aggregate(archive="0" * 12)
        self.assertEqual(code, 1)
        self.assertIn("this attempt built 000000000000", summary)

    def test_the_wait_for_evidence_ends_when_github_does_not_answer(self):
        bridge = shards_mod.load_bridge()
        refuse = lambda *args: (_ for _ in ()).throw(bridge.BridgeError("answered 403"))  # noqa: E731
        with patch.object(bridge.GitHub, "jobs", refuse), patch.object(shards_mod, "load_bridge", return_value=bridge):
            code, waited = self.wait([])
        self.assertEqual(code, 0)
        self.assertLessEqual(waited, 4 * 60)
        self.assertGreaterEqual(waited, 3 * 60)

    def test_waiting_leaves_most_of_the_hourly_requests_of_the_repository(self):
        # 1,000 an hour for all runs. GitHub gives an account five Macs at a time.
        waiting = 5 * 3600 / shards_mod.BUILD_POLL_SECONDS
        self.assertLess(waiting + 2 * 2 * 3600 / shards_mod.EVIDENCE_POLL_SECONDS, 900)

    def test_a_hung_scenario_leaves_time_for_its_evidence(self):
        import yaml
        verifier = self.repo / "scripts" / "verify"
        verifier.write_text(verifier.read_text().replace(
            "mkdir -p", '[ "$scenario" != beta ] || /bin/sleep 60\nmkdir -p', 1))
        output = self.root / "hung"
        with redirect_stdout(io.StringIO()):
            code = shards_mod.main(["run-shard", "--root", str(self.repo), "--shard", "1", "--total", "1",
                                    "--source-sha", SHA, "--zip", str(self.build_dir / "ok-player-macos-arm64.zip"),
                                    "--output", str(output), "--minutes", "0.02"])
        self.assertEqual(code, 1)
        manifest = json.loads((output / "shard-meta/shard-1.json").read_text())
        self.assertLess(manifest["elapsed_seconds"], 30)
        self.assertEqual(len(manifest["tasks"]), 5, "what did not run is listed too")
        self.assertIn("not_run", [task["verdict_status"] for task in manifest["tasks"]])
        run = next(step["run"] for step in yaml.safe_load(TAKEOVER.read_text())["runs"]["steps"]
                   if step.get("id") == "verify")
        minutes = int(re.search(r"--minutes (\d+)", run)[1])
        jobs = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())["jobs"]
        limits = [step["timeout-minutes"] for job in ("build", "helpers") for step in jobs[job]["steps"]
                  if step.get("uses") == "./.github/actions/verify-macos-part"]
        # A lost claim can cost four minutes before the part, broken uploads two after it.
        self.assertGreaterEqual(min(limits), minutes + 4 + 2)

    def test_an_unreadable_list_leaves_the_decision_to_the_claim(self):
        def unreadable():
            raise OSError("502")
        with redirect_stdout(io.StringIO()):
            self.assertEqual(shards_mod.next_part(unreadable, 3, self.archive, 1, 0, {1: [1, 0]}), (2, 1))
            self.assertIsNone(shards_mod.next_part(unreadable, 3, self.archive, 1, 0, dict.fromkeys((1, 2, 3), [1, 0])))

    def test_a_helper_goes_on_once_the_app_is_stored(self):
        bridge = shards_mod.load_bridge()

        def build(status, *steps, attempt=2):
            return [{"name": bridge.BUILD_JOB, "status": status, "run_attempt": attempt,
                     "steps": [{"name": name, "conclusion": conclusion} for name, conclusion in steps]}]

        handover = shards_mod.HANDOVER_STEP
        args = type("Args", (), dict(repo="o/r", api=self.hosted.url, run_id="7", attempt=2, once=False, mac=False,
                                     github_output=None))
        for history, code in (
                ([build("queued"), build("in_progress", ("Build app", None)),
                  build("in_progress", ("Build app", "success"), (handover, "success"))], 0),
                ([build("in_progress", ("Build app", "failure"), (handover, None))], 1),
                ([build("completed")], 1),
                # The list can still show the attempt before this one.
                ([build("completed", attempt=1), build("completed", (handover, "success"))], 0)):
            states, slept = iter(history), []
            self.hosted.jobs = next(states)

            def sleep(seconds):
                slept.append(seconds)
                self.hosted.jobs = next(states)

            with self.subTest(history=history), redirect_stdout(io.StringIO()):
                self.assertEqual(shards_mod.cmd_wait_for_build(args, sleep=sleep), code)
                self.assertEqual(len(slept), len(history) - 1)

    def test_helpers_are_asked_for_once_the_build_has_its_mac(self):
        build = {"name": shards_mod.load_bridge().BUILD_JOB, "run_attempt": 1, "steps": []}
        for history, code in ((("queued", "queued", "in_progress"), 0), (("queued", "completed"), 1)):
            states, slept = iter(history), []

            def step(seconds=None):
                slept.append(seconds)
                self.hosted.jobs = [{**build, "status": next(states)}]

            step()
            args = type("Args", (), dict(repo="o/r", api=self.hosted.url, run_id="7", attempt=1, once=False,
                                         mac=True, github_output=None))
            with redirect_stdout(io.StringIO()):
                self.assertEqual(shards_mod.cmd_wait_for_build(args, sleep=step), code)
            self.assertEqual(len(slept), len(history))

    def test_a_helper_without_a_mac_is_no_cause_and_no_error(self):
        HostedMac(self, 0).work()
        bridge = shards_mod.load_bridge()
        spare = {"id": 5, "name": f"{bridge.HELPER_JOB} (1)", "status": "completed", "conclusion": "cancelled",
                 "runner_id": 0, "steps": []}
        self.assertIsNone(shards_mod.classify_earlier_jobs(bridge, [spare], {}, SHA))
        build = {"id": 1, "name": bridge.BUILD_JOB, "status": "completed", "conclusion": "failure",
                 "runner_id": 3, "steps": [{"name": "Build app", "conclusion": "failure"}]}
        waited = {"id": 2, "name": f"{bridge.HELPER_JOB} (2)", "status": "completed", "conclusion": "failure",
                  "runner_id": 4, "steps": [{"name": bridge.WAIT_STEPS[1], "conclusion": "failure"}]}
        causes = [line for line in shards_mod.classify_earlier_jobs(bridge, [build, waited, spare], {}, SHA).lines
                  if line.startswith("Cause:")]
        self.assertEqual(len(causes), 1, causes)
        self.assertIn(bridge.BUILD_JOB, causes[0])

    # The unit tests are parts of the same run.

    def forget_units(self):
        self.hosted.names[:] = [name for name in self.hosted.names if not name.startswith("macos-unit-tests-")]

    def failing_stage(self, stage):
        self.unit_script.write_text(f'echo "ran $1"\n[ "$1" != {stage} ]\n')

    def test_a_helper_tests_the_rust_code_before_there_is_an_app(self):
        self.forget_units()
        helper, builder = HostedMac(self, 1), HostedMac(self, 0)
        archive = helper.temp / "build-artifact/ok-player-macos-arm64.zip"
        archive.rename(self.root / "not-built-yet")
        self.assertEqual(helper.take_units(1), "1")
        self.assertEqual(HostedMac(self, 2).take_units(1), None, "it is taken")
        self.assertEqual(HostedMac(self, 2).take_units(2), "2")
        self.assertEqual([builder.take_units(part) for part in (3, 1, 2)], ["3", None, None])
        self.assertEqual(self.open_parts_at_the_end(), 1, "the scenarios are left")
        builder.work()
        self.assertEqual(self.open_parts_at_the_end(), 0)
        code, summary = self.aggregate()
        self.assertEqual(code, 0, summary)
        self.assertIn("unit tests 1 (Rust session and FFI): ffi exit=0", summary)

    def test_the_build_mac_alone_runs_every_unit_test_too(self):
        self.forget_units()
        mac = HostedMac(self, 0)
        self.assertEqual([mac.take_units(part) for part in (3, 1, 2)], ["3", "1", "2"])
        self.assertEqual(mac.work(), ["1", "2", "3"])
        self.assertEqual(self.wait([]), (0, 0))
        self.assertEqual(self.aggregate()[0], 0)

    def test_a_failed_unit_test_ends_the_run_at_once_and_red(self):
        self.forget_units()
        self.failing_stage("session-build")
        helper, builder = HostedMac(self, 1), HostedMac(self, 0)
        self.assertEqual(helper.take_units(1), "1")
        self.assertEqual(helper.job_env, {"OKP_UNIT_FAILED": "true"})
        name, = [name for name in self.hosted.names if name.startswith("macos-unit-tests-")]
        self.assertIn("-1-failed-", name)
        record = json.loads((self.hosted.contents[name] / "unit-meta/unit-1.json").read_text())
        self.assertEqual([(stage["stage"], stage["exit"]) for stage in record["stages"]],
                         [("ffi", 0), ("session-build", 1)], "a stage after a failed one proves nothing")
        self.assertEqual(builder.work(), [], "no Mac verifies the app of a red run")
        self.assertEqual(self.open_parts_at_the_end(), 0, "and that Mac is not the cause")
        self.assertEqual(self.wait([self.helper("in_progress")]), (0, 0))
        code, summary = self.aggregate()
        self.assertEqual(code, 1)
        self.assertIn("Unit tests 'Rust session and FFI': stage session-build ended with exit 1", summary)
        self.assertIn("did not run: session", summary)

    def test_a_mac_lost_in_the_unit_tests_fails_the_run_and_a_second_attempt_repeats_only_them(self):
        self.forget_units()
        HostedMac(self, 1).take_units(2)
        self.hosted.names.append(shards_mod.claim_name(1, shards_mod.unit_id(SHA, 1, self.archive), 1, 1, f"{SHA}-7", units=True))
        builder = HostedMac(self, 0)
        self.assertEqual([builder.take_units(part) for part in (3, 1)], ["3", None])
        builder.work()
        waiting = self.wait([self.helper("in_progress")], on_sleep=lambda: self.hosted.jobs.clear())
        self.assertEqual(waiting, (0, shards_mod.EVIDENCE_POLL_SECONDS), "only while that Mac works")
        code, summary = self.aggregate()
        self.assertEqual(code, 1)
        self.assertIn("Unit tests 'Rust session and FFI' have no result", summary)
        again = HostedMac(self, 0, attempt=2)
        self.assertEqual([again.take_units(part) for part in (3, 1, 2)], [None, "1", None])
        self.assertEqual(self.aggregate()[0], 0)

    def test_the_aggregate_asks_for_every_stage_of_every_unit_test_part(self):
        HostedMac(self, 0).work()
        self.assertEqual(self.aggregate()[0], 0)
        for part, stages in UNIT_STAGES.items():
            name = next(name for name in self.hosted.names if name.startswith(f"macos-unit-tests-{part}-"))
            good = self.hosted.contents[name]
            for index, broken in enumerate((dict(stages=stages[:-1]), dict(stages=()), dict(source_sha="b" * 40),
                                            dict(failing=stages[-1]))):
                with self.subTest(part=part, **broken):
                    self.hosted.contents[name] = make_unit_evidence(self.root / f"broken-{part}-{index}", part, **broken)
                    self.assertEqual(self.aggregate()[0], 1)
            self.hosted.contents[name] = good
            with self.subTest(part=part, missing=True):
                self.hosted.names.remove(name)
                self.assertEqual(self.aggregate()[0], 1)
                self.hosted.names.append(name)

    def test_the_unit_tests_are_asked_for_even_when_no_scenario_is(self):
        for units, code in ((True, 0), (False, 1)):
            shards = Path(tempfile.mkdtemp(dir=self.root))
            if units:
                make_all_unit_evidence(shards)
            self.assertEqual(shards_mod.main([
                "aggregate", "--root", str(self.repo), "--mode", "skip", "--source-sha", SHA, "--build-dir",
                str(self.build_dir), "--shards-dir", str(shards), "--output", tempfile.mkdtemp(dir=self.root)]), code)

    def test_a_mac_that_leaves_unit_tests_to_nobody_ends_red(self):
        HostedMac(self, 0).work()
        self.assertEqual(self.open_parts_at_the_end(), 0)
        self.forget_units()
        self.assertEqual(self.open_parts_at_the_end(), 1)

    def test_a_helper_looks_once_whether_the_app_is_there(self):
        bridge = shards_mod.load_bridge()
        output = self.root / "built"

        def look(status, *steps):
            output.write_text("")
            self.hosted.jobs = [{"name": bridge.BUILD_JOB, "status": status, "run_attempt": 1,
                                 "steps": [{"name": name, "conclusion": "success"} for name in steps]}]
            with redirect_stdout(io.StringIO()):
                return shards_mod.main(["wait-for-build", "--once", "--repo", "o/r", "--run-id", "7", "--attempt", "1",
                                        "--api", self.hosted.url, "--github-output", str(output)]), output.read_text()

        self.assertEqual(look("queued"), (0, ""))
        self.assertEqual(look("in_progress", shards_mod.HANDOVER_STEP), (0, "built=true\n"))
        self.assertEqual(look("completed"), (1, ""))


class UnitTestScriptTests(unittest.TestCase):
    """The scripts run the same tests whether one Mac builds and tests or several share the stages."""

    # Notes every call, and leaves the files the build script goes on with.
    TOOL = """#!/bin/sh
echo "$(basename "$0") $*" >> "$CALLS"
case "$(basename "$0") $*" in
  "cargo build"*okp-updater*) mkdir -p "$CARGO_TARGET_DIR/$T"; : > "$CARGO_TARGET_DIR/$T/okp-updater"
     printf '#!/bin/sh\\n: > "$1"\\n' > "$CARGO_TARGET_DIR/$T/okp-macos-document-types"
     chmod +x "$CARGO_TARGET_DIR/$T/okp-macos-document-types" ;;
  "cargo build"*okp-ffi*) out="$CARGO_TARGET_DIR/$T/build/okp-ffi-1/out"; mkdir -p "$out"; : > "$out/okp_core.h"
     [ "$LIBRARY" != "no header" ] || exit 101
     echo '{"reason":"compiler-artifact","package_id":"path+file:///r/okp-core#0.1.0"}'
     echo '{"reason":"build-script-executed","package_id":"path+file:///r/okp-ffi#0.1.0","out_dir":"'"$out"'"}'
     # The library takes longer than its header: it ends once the shell is being compiled.
     for _ in $(seq 100); do ! grep -q "^swift build.*--target" "$CALLS" || break; sleep 0.1; done
     grep -q "^swift build.*--target" "$CALLS" || exit 99
     [ "$LIBRARY" != fails ] || { echo "error: broken library" >&2; exit 101; }
     [ "$LIBRARY" != killed ] || { kill -9 $(cat "$OKP_MACOS_WORK/library.pid"); exit 0; }
     : > "$CARGO_TARGET_DIR/$T/libokp_ffi.dylib" ;;
  "swift build"*--target*) [ -z "$SHELL_FAILS" ] || { echo "error: broken shell"; exit 1; } ;;
  "swift build"*--show-bin-path*) echo "$BIN_PATH" ;;
  xcrun*) echo /sdk ;;
  nm*) for end in start finish free; do [ "$end" = "$NO_SYMBOL" ] || echo "_okp_pairing_phone_$end"; done ;;
  "ditto -x"*) mkdir -p "$4/OK Player.app/Contents/Frameworks"; : > "$4/OK Player.app/Contents/Frameworks/libokp_ffi.dylib" ;;
esac
"""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="okp-units-")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.repo = self.root / "repo"
        for name in ("scripts/build-macos-preview.sh", "scripts/macos-unit-tests.sh"):
            (self.repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name, self.repo / name)
        (self.repo / "macos/Sources/COKPCore").mkdir(parents=True)
        (self.repo / "scripts/generate-macos-palette.py").write_text("")
        # In place of the updater tests: which program they were given, and how they end.
        (self.repo / "scripts/tests").mkdir()
        (self.repo / "scripts/tests/signed-updater-macos.Tests.py").write_text(
            "import os, sys\n"
            "program, = sys.argv[1:]\n"
            "with open(os.environ['CALLS'], 'a') as calls:\n"
            "    print('updater test', os.path.relpath(program, os.environ['CARGO_TARGET_DIR']), file=calls)\n"
            "sys.exit(int(os.environ.get('UPDATER_TESTS', 0)))\n")
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True)
        subprocess.run(["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q",
                        "--allow-empty", "-m", "x"], check=True)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name in ("cargo", "swift", "xcrun", "nm", "otool", "install_name_tool", "plutil", "ditto", "shasum"):
            (self.bin / name).write_text(self.TOOL)
            (self.bin / name).chmod(0o755)
        # Hosted, the script would install a gpg that is missing.
        (self.bin / "gpg").write_text("#!/bin/sh\n")
        (self.bin / "gpg").chmod(0o755)
        (self.bin / "sleep").write_text("#!/bin/sh\nexec /bin/sleep 0.05\n")
        (self.bin / "sleep").chmod(0o755)
        for folder in ("prefix/lib", "swift-out", "receipt"):
            (self.root / folder).mkdir(parents=True)
        (self.root / "prefix/lib/libmpv.dylib").touch()
        (self.root / "swift-out/ok-player").touch()
        (self.root / "receipt/okp_core.h").touch()

    def calls(self, script, *arguments, stages=(), **environment):
        """(result, what Cargo, Swift and the updater tests were asked for), of one process or one per stage."""
        calls = self.root / "calls"
        calls.write_text("")
        work = Path(tempfile.mkdtemp(dir=self.root))
        env = {
            "PATH": f"{self.bin}:/usr/bin:/bin", "HOME": str(self.root), "CALLS": str(calls),
            "T": "aarch64-apple-darwin/release", "BIN_PATH": str(self.root / "swift-out"),
            "OKP_MPV_PREFIX": str(self.root / "prefix"), "OKP_MACOS_OUTPUT": tempfile.mkdtemp(dir=self.root),
            "CARGO_TARGET_DIR": tempfile.mkdtemp(dir=self.root), "OKP_MACOS_MAIN_REF": "HEAD",
            "OKP_MACOS_WORK": str(work), "OKP_MACOS_RECEIPT": str(self.root / "receipt"), **environment}
        for step in [arguments] if not stages else [(stage,) for stage in stages]:
            result = subprocess.run(["bash", str(self.repo / "scripts" / script), *step], text=True,
                                    capture_output=True, env=env, timeout=60)
            if result.returncode:
                break
        lines = [line.replace(str(work), "WORK").strip() for line in calls.read_text().splitlines()]
        return result, [line for line in lines if line.startswith(("cargo", "swift", "updater"))]

    @staticmethod
    def builds_tested_updater(call):
        """The debug updater, which only its tests need. The app has the one of `--release`."""
        return call.startswith("cargo build") and "--bin okp-updater" in call and "--release" not in call

    @classmethod
    def of_tests(cls, calls):
        return sorted(call for call in calls if cls.builds_tested_updater(call)
                      or call.split()[1] == "test" and "--no-run" not in call)

    def test_the_stages_of_the_workflow_are_every_test_of_a_whole_build(self):
        _, whole = self.calls("build-macos-preview.sh")
        # Three of Cargo, the updater's with the program they need, and Swift's.
        self.assertEqual(len(self.of_tests(whole)), 6, whole)
        shared = []
        for stages in UNIT_STAGES.values():
            for stage in stages:
                result, calls = self.calls("macos-unit-tests.sh", stage)
                self.assertEqual(result.returncode, 0, result.stderr)
                shared += calls
        self.assertEqual(self.of_tests(shared), self.of_tests(whole))

    def test_both_jobs_set_every_variable_the_stages_need(self):
        import yaml
        script = (ROOT / "scripts/macos-unit-tests.sh").read_text()
        needed = set(re.findall(r"\$\{(OKP_\w+):\?", script)) | {"CARGO_TARGET_DIR"}
        self.assertLessEqual({"OKP_MACOS_RECEIPT", "OKP_MACOS_WORK", "OKP_MPV_PREFIX"}, needed)
        jobs = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())["jobs"]
        inputs = re.findall(r'echo "(\w+)=', (ROOT / "scripts/macos-ci-inputs.sh").read_text())
        for job in ("build", "helpers"):
            steps = jobs[job]["steps"]
            first = next(i for i, step in enumerate(steps) if "run-unit" in step.get("run", ""))
            before = "\n".join(step.get("run", "") for step in steps[:first])
            exported = dict(re.findall(r'echo "(\w+)=([^"]*)"', before))
            self.assertLessEqual(needed, {*exported, *inputs}, job)
            # Where the build leaves the app and a helper downloads it.
            self.assertEqual(exported["OKP_MACOS_RECEIPT"], "$RUNNER_TEMP/build-artifact")
            swift = next(step for step in steps if step.get("run", "").split("--source-sha")[0].strip().endswith("--stage swift"))
            self.assertEqual(swift["env"]["OKP_MACOS_OUTPUT"], "${{ runner.temp }}/units/3/unit-tests")
            self.assertIn('--output "$RUNNER_TEMP/units/3"', swift["run"])

    def test_the_session_tests_find_the_pinned_ffmpeg_under_its_usual_name(self):
        # A hosted Mac has no ffmpeg of its own, and the pinned one is called ffmpeg-macos-….
        pinned = self.root / "ffmpeg-macos-aarch64"
        pinned.write_text('#!/bin/sh\necho "cargo used the pinned one" >> "$CALLS"\n')
        pinned.chmod(0o755)
        (self.bin / "ffmpeg").write_text('#!/bin/sh\necho "cargo used the one in PATH" >> "$CALLS"\n')
        (self.bin / "ffmpeg").chmod(0o755)
        (self.bin / "cargo").write_text(self.TOOL + "\nffmpeg\n")
        for stage, environment, used in (("session", {"OKP_VERIFY_FFMPEG": str(pinned)}, "the pinned one"),
                                         ("session", {}, "the one in PATH"),
                                         ("core", {"OKP_VERIFY_FFMPEG": str(pinned)}, "the one in PATH")):
            with self.subTest(stage=stage, **environment):
                result, calls = self.calls("macos-unit-tests.sh", stage, **environment)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual({call for call in calls if call.startswith("cargo used")}, {f"cargo used {used}"})

    def test_the_session_stage_runs_what_the_stage_before_it_compiled(self):
        # A crate that only one of them names would be compiled in the minutes of the tests.
        (compiled,), (ran,) = (self.calls("macos-unit-tests.sh", stage)[1] for stage in ("session-build", "session"))
        self.assertEqual(compiled, f"{ran} --no-run")
        for crate in ("okp-session", "okp-mpv"):
            self.assertIn(f"-p {crate}", ran)

    def test_the_core_stage_runs_the_updater_tests_with_the_updater_it_has_built(self):
        result, calls = self.calls("macos-unit-tests.sh", "core")
        self.assertEqual(result.returncode, 0, result.stderr)
        core, build, tests = calls
        self.assertIn("--lib -p okp-core", core)
        self.assertTrue(self.builds_tested_updater(build), build)
        self.assertIn("--target aarch64-apple-darwin", build)
        self.assertEqual(tests, "updater test aarch64-apple-darwin/debug/okp-updater")

    def test_the_updater_tests_decide_how_the_core_stage_ends(self):
        # 75: there is no gpg, and nothing was tested. A Mac of a developer builds on, the hosted check does not.
        for status, hosted, ends in ((1, "", 1), (1, "true", 1), (75, "", 0), (75, "true", 75)):
            with self.subTest(status=status, hosted=hosted):
                result, calls = self.calls("macos-unit-tests.sh", "core", UPDATER_TESTS=str(status), GITHUB_ACTIONS=hosted)
                self.assertEqual(result.returncode, ends, result.stderr)
                self.assertEqual(len(calls), 3, calls)
                self.assertEqual("NOT RUN" in result.stderr, (status, hosted) == (75, ""), result.stderr)

    def test_the_app_alone_runs_no_test_and_builds_the_same(self):
        _, whole = self.calls("build-macos-preview.sh")
        _, app = self.calls("build-macos-preview.sh", "app")
        self.assertEqual(self.of_tests(app), [])
        self.assertEqual(sorted(app), sorted(call for call in whole if call not in self.of_tests(whole)))
        self.assertEqual(sum("--release" in call or "-c release" in call for call in app), 5, app)

    STAGES = ("library", "shell", "updater", "package")

    def test_the_steps_of_the_workflow_build_what_one_call_builds(self):
        import yaml
        steps = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())["jobs"]["build"]["steps"]
        used = re.findall(r"build-macos-preview\.sh (\w+)", " ".join(step.get("run", "") for step in steps))
        self.assertEqual(tuple(used), self.STAGES)
        _, app = self.calls("build-macos-preview.sh", "app")
        result, staged = self.calls("build-macos-preview.sh", stages=self.STAGES)
        # Past the build itself this tree has nothing to package.
        self.assertIn("generate-macos-info-plist.py", result.stderr)
        self.assertEqual(sorted(staged), sorted(app))

    def test_a_failure_beside_the_other_stages_is_red_with_its_log(self):
        for environment, stage, words in (
                ({"LIBRARY": "no header"}, "library", "library ended with 101"),
                ({"LIBRARY": "fails"}, "shell", "error: broken library"),
                ({"LIBRARY": "killed"}, "shell", "library ended with killed"),
                ({"NO_SYMBOL": "finish"}, "shell", "does not export okp_pairing_phone_finish"),
                ({"SHELL_FAILS": "1"}, "package", "error: broken shell")):
            with self.subTest(**environment):
                before = self.STAGES[:self.STAGES.index(stage)]
                if before:
                    self.assertEqual(self.calls("build-macos-preview.sh", stages=before, **environment)[0].returncode, 0)
                for run in (dict(stages=(*before, stage)), dict()):
                    result, calls = self.calls("build-macos-preview.sh", *([] if run else ["app"]), **run, **environment)
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn(words, result.stdout + result.stderr)
                    self.assertFalse(any("--product" in call for call in calls), "nothing is linked")

    @unittest.skipUnless(sys.platform == "linux", "asks Linux for a parent that collects nobody")
    def test_a_killed_stage_that_nobody_collects_has_ended(self):
        # As in a container whose first process does not collect what its children leave behind.
        ctypes.CDLL(None).prctl(36, 1, 0, 0, 0)  # PR_SET_CHILD_SUBREAPER
        self.addCleanup(ctypes.CDLL(None).prctl, 36, 0, 0, 0, 0)
        result, _ = self.calls("build-macos-preview.sh", stages=("library", "shell"), LIBRARY="killed")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("library ended with killed", result.stdout + result.stderr)

    def test_a_single_stage_needs_the_folder_the_stages_share(self):
        self.assertNotEqual(self.calls("build-macos-preview.sh", "shell", OKP_MACOS_WORK="")[0].returncode, 0)

    def test_an_unknown_stage_or_mode_is_refused(self):
        self.assertEqual(self.calls("macos-unit-tests.sh", "sessions")[0].returncode, 64)
        self.assertEqual(self.calls("macos-unit-tests.sh")[0].returncode, 64)
        self.assertEqual(self.calls("build-macos-preview.sh", "apps")[0].returncode, 64)

    def test_a_failed_test_is_the_exit_code(self):
        (self.bin / "cargo").write_text(self.TOOL + 'case "$2" in test) exit 101;; esac\n'.replace("$2", "$1"))
        self.assertEqual(self.calls("macos-unit-tests.sh", "core")[0].returncode, 101)
        result, calls = self.calls("build-macos-preview.sh")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(calls), 1, "a whole build stops at the first failed test")


class WorkflowContractTests(unittest.TestCase):
    def test_both_kinds_of_mac_can_run_every_unit_test_stage(self):
        import yaml
        jobs = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())["jobs"]
        for job_id in ("build", "helpers"):
            steps = jobs[job_id]["steps"]
            texts = [step.get("run", "") for step in steps]
            found = [tuple(re.search(r"run-unit --part (\d) --stage (\S+)", text).groups())
                     for text in texts if "run-unit" in text]
            self.assertEqual(sorted(found), sorted((str(part), stage) for part, stages in UNIT_STAGES.items()
                                                   for stage in stages))
            # A stage records its own failure; the job then ends on it before any scenario.
            stops = [index for index, step in enumerate(steps) if step.get("if") == "env.OKP_UNIT_FAILED == 'true'"]
            last_unit = max(index for index, text in enumerate(texts) if "run-unit" in text)
            first_part = min(index for index, step in enumerate(steps)
                             if step.get("uses") == "./.github/actions/verify-macos-part")
            self.assertTrue(any(last_unit < index < first_part for index in stops), job_id)
            for index in stops:
                self.assertIn("exit 1", steps[index]["run"])
                self.assertNotIn("continue-on-error", steps[index])
            # The scenarios run the packaged app on a Mac without the runtime and the build tree.
            clean = next(index for index, step in enumerate(steps)
                         if step.get("name") == "Leave only the packaged app on this Mac")
            self.assertTrue(last_unit < clean < first_part)
        build = [step.get("name") for step in jobs["build"]["steps"]]
        self.assertLess(build.index(shards_mod.HANDOVER_STEP), build.index("Take the Swift tests"))

    def test_workflow_builds_once_shards_verify_and_publishes_one_final_player_artifact(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())
        jobs = workflow["jobs"]
        self.assertEqual(set(jobs), {"build", "gate", "helpers", "aggregate"})
        # The verdict must not wait for a helper that GitHub gives no Mac.
        self.assertEqual(jobs["aggregate"]["needs"], "build")
        # A failed build job is red whatever helpers find, so nobody waits for them.
        wait = next(step for step in jobs["aggregate"]["steps"] if "wait-for-evidence" in step.get("run", ""))
        self.assertIn("needs.build.result == 'success'", wait["if"].split(" && "))
        merge = next(step for step in jobs["aggregate"]["steps"] if "shards.py aggregate" in step.get("run", ""))
        self.assertIn('--archive "${{ needs.build.outputs.archive }}"', merge["run"])
        # Asked for when the build has its Mac, not when the app is built: the Rust tests need no app.
        self.assertEqual(jobs["helpers"]["needs"], "gate")
        self.assertNotIn("needs", jobs["gate"])
        self.assertEqual(jobs["gate"]["runs-on"], "ubuntu-latest")
        self.assertIn("wait-for-build --mac", jobs["gate"]["steps"][-1]["run"])
        self.assertEqual(jobs["gate"]["name"], shards_mod.load_bridge().GATE_JOB)
        # Ten repeats of the longest scenario take 25 minutes in one step.
        first = next(step for step in jobs["build"]["steps"] if step.get("name") == "Verify a part (1)")
        self.assertGreaterEqual(first["timeout-minutes"], 30)
        # A refused helper neither ends the others nor the asking: the next one takes its turn.
        strategy = jobs["helpers"]["strategy"]
        self.assertFalse(strategy["fail-fast"])
        self.assertEqual(strategy["max-parallel"], 3)
        self.assertGreaterEqual(len(strategy["matrix"]["helper"]), 3 * strategy["max-parallel"])
        bridge = shards_mod.load_bridge()
        self.assertTrue(jobs["helpers"]["name"].startswith(bridge.HELPER_JOB))
        for job_id in ("build", "helpers"):
            named = [step.get("name") for step in jobs[job_id]["steps"]]
            self.assertLessEqual(set(bridge.WAIT_STEPS) if job_id == "helpers" else set(), set(named))
            self.assertEqual(jobs[job_id]["permissions"], {"contents": "read", "actions": "read"})
        for job_id in ("build", "helpers"):
            names = [step.get("name") for step in jobs[job_id]["steps"]]
            takes = [step for step in jobs[job_id]["steps"]
                     if step.get("uses") == "./.github/actions/verify-macos-part"]
            # Each step settles who has one part, and one is spare for an upload that broke.
            self.assertGreater(len(takes), shards_mod.DEFAULT_SHARD_COUNT)
            self.assertGreater(names.index("Remove the temporary signing keychain"),
                               max(jobs[job_id]["steps"].index(step) for step in takes))
        build = [step.get("name") for step in jobs["build"]["steps"]]
        self.assertLess(build.index("Upload build receipt for verification shards"),
                        build.index(shards_mod.HANDOVER_STEP))

        uploaded = []
        for job_id, job in jobs.items():
            for step in job.get("steps", []):
                uses = step.get("uses", "")
                if uses.startswith("actions/upload-artifact@"):
                    uploaded.append((job_id, step["with"]["name"]))
        player_uploads = [entry for entry in uploaded if entry[1].startswith("macos-player-")]
        self.assertEqual(len(player_uploads), 1, uploaded)
        self.assertEqual(player_uploads[0][0], "aggregate")
        self.assertEqual(player_uploads[0][1], "macos-player-${{ env.SOURCE_SHA }}-${{ github.run_id }}")

    def test_aggregate_names_the_cause_before_it_downloads_anything(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())
        aggregate = workflow["jobs"]["aggregate"]
        self.assertEqual(aggregate["permissions"].get("actions"), "read")
        self.assertEqual(aggregate["permissions"].get("checks"), "read")
        steps = aggregate["steps"]
        names = [step.get("name", step.get("uses", "")) for step in steps]
        classify = names.index("Name why an earlier job failed")
        downloads = [i for i, step in enumerate(steps)
                     if step.get("uses", "").startswith("actions/download-artifact@")]
        self.assertTrue(downloads and all(classify < i for i in downloads), names)
        self.assertIn("classify-jobs", steps[classify]["run"])
        self.assertTrue(steps[classify].get("continue-on-error"))
        receipt = steps[names.index("Download built app receipt")]
        self.assertIn("steps.earlier.outputs.runner_allocation", receipt["if"])
        merge = steps[names.index("Merge evidence and verify shard completeness")]
        self.assertIn('--jobs-json "$RUNNER_TEMP/run-jobs.json"', merge["run"])



class FeedbackReceiverTests(unittest.TestCase):
    """The loopback issue tracker of the `feedback-dialog` scenario."""

    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location("verify_macos_local", ROOT / "scripts" / "verify-macos-local.py")
        cls.local = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.local)

    def send(self, report_id=b"0d1c5b0e-8f52-4c1b-9d0a-6a4f1f2f7c33", **meta):
        meta = {"version": "0.11.0", "source": SHA, "os": "macOS", "os_version": "26", "arch": "aarch64",
                "channel": "beta", **meta}
        fields = {"text": "OK Player verifier \u2014 light".encode(), "kind": b"bug",
                  "meta": json.dumps(meta).encode(), "install_id": b"5f0c7a52-3d0e-4c55-9a55-0f3f6d6f2a11",
                  "screenshot": b"\x89PNG\r\n\x1a\n", "log": b'{"playback":"paused"}'}
        if report_id is not None:
            fields["report_id"] = report_id
        body = b"".join(b'--b\r\nContent-Disposition: form-data; name="%s"\r\n\r\n%s\r\n' % (name.encode(), value)
                        for name, value in fields.items()) + b"--b--\r\n"
        with tempfile.TemporaryDirectory() as folder:
            with self.local.feedback_fixture(Path(folder), "light") as address:
                client = http.client.HTTPConnection(address.split("/")[2], timeout=5)
                client.request("POST", "/api/feedback/ok-player", body,
                               {"Content-Type": "multipart/form-data; boundary=b"})
                status = client.getresponse().status
                client.close()
            return status, len(json.loads((Path(folder) / "feedback-loopback.json").read_text()))

    def test_a_published_build_reports_without_a_test_mark(self):
        self.assertEqual(self.send(build="2037.1671"), (201, 1))
        self.assertEqual(self.send(build="2037.1671", test_build="main 2037 + #7"), (400, 0))

    def test_a_test_build_names_what_it_is_made_of(self):
        self.assertEqual(self.send(build="2037.1001671", test_build="main 2037 (01234567) + #7"), (201, 1))
        self.assertEqual(self.send(build="2037.1001671"), (400, 0))
        self.assertEqual(self.send(build="2037.1001671", test_build=" "), (400, 0))

    def test_a_report_names_itself_by_a_random_key(self):
        self.assertEqual(self.send(build="2037.1671", report_id=None), (400, 0))
        for key in (b"", b"not a key", b"6ba7b810-9dad-11d1-80b4-00c04fd430c8"):
            self.assertEqual(self.send(build="2037.1671", report_id=key), (400, 0), key)

    def test_an_unknown_field_is_refused(self):
        self.assertEqual(self.send(build="2037.1671", file_name="holiday.mkv"), (400, 0))


class JellyfinFixtureTests(unittest.TestCase):
    """What the synthetic servers say to the list of all folders (#1741)."""

    def test_the_list_of_all_folders_is_answered_for_exactly_its_question(self):
        hover = runpy.run_path(str(ROOT / "scripts/verify-jellyfin-hover.py"))
        history = runpy.run_path(str(ROOT / "scripts/verify-jellyfin-history.py"))
        serve = runpy.run_path(str(ROOT / "scripts/tests/serve-fake-jellyfin.py"))

        def ask(handler, server, token, **changed):
            query = urlencode({**hover["FOLDER_LIST"], **changed})
            client, peer = socket.socketpair()
            with client, peer:
                client.settimeout(2)
                client.sendall(f"GET /Items?{query} HTTP/1.1\r\nAuthorization: Token=\"{token}\"\r\n\r\n".encode("ascii"))
                client.shutdown(socket.SHUT_WR)
                handler(peer, ("127.0.0.1", 0), server)
                with http.client.HTTPResponse(client) as response:
                    response.begin()
                    return response.status, response.read()

        servers = [(hover["Fixture"], "fixture"), (serve["Fixture"], "fixture"), (history["History"], "fixture"),
                   (history["Series"], "fixture"), (history["Libraries"], "viewer-fixture")]
        for handler, token in servers:
            with self.subTest(handler=handler.__name__):
                server = SimpleNamespace(fixture=({"RunTimeTicks": 300_000_000}, {}, b"", b""), copies=False,
                                         account="Viewer", events=[], http_errors=Counter())
                status, body = ask(handler, server, token)
                reply = json.loads(body)
                self.assertEqual((status, reply["TotalRecordCount"]), (200, len(reply["Items"])))
                listed = {row["Id"] for row in reply["Items"]}
                self.assertEqual(len(listed), len(reply["Items"]))
                self.assertTrue(all(row["Type"] in ("Folder", "Series", "Season") for row in reply["Items"]))
                # What browsing shows is not in a folder that could hide it by its name.
                adult = [row for row in reply["Items"] if row["Name"] == "Adult"]
                self.assertFalse(any(row["ParentId"] in listed for row in adult))
                self.assertEqual(ask(handler, server, token, limit="250")[0], 400)

    def test_each_policy_reads_the_list_of_all_folders_at_most_once(self):
        ordered = runpy.run_path(str(ROOT / "scripts/verify-jellyfin-history.py"))["Libraries"].ordered
        events = [f"Viewer/{action}" for action in (
            "login", "views", "folders", "Vinyl", "studio-ancestry", "Studio", "Night Shift@0", "Night Shift@36",
            "Live Sessions", "On Stage", "Cinema", "edition", "details", "similar", "renamed", "folders",
            "Cinema", "private-Vinyl", "studio-ancestry", "logout")]
        events += [f"Guest/{action}" for action in ("login", "views", "folders", "Cinema", "logout")]
        self.assertTrue(ordered(events))
        self.assertFalse(ordered([event for event in events if event != "Guest/folders"]))
        self.assertFalse(ordered(["Viewer/folders", *events]))
        self.assertFalse(ordered([*events[:4], "Viewer/unexpected-get", *events[4:]]))


if __name__ == "__main__":
    unittest.main()

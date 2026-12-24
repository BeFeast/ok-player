#!/usr/bin/env python3
"""Tests for sharded macOS 2x verification planning, execution, and aggregation."""
from contextlib import redirect_stdout
import hashlib
import http.client
import importlib.util
import io
import json
import os
from pathlib import Path
import plistlib
import shutil
import runpy
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
import zlib
from unittest.mock import patch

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


def make_fake_build_dir(build_dir, source_sha=SHA):
    build_dir.mkdir(parents=True, exist_ok=True)
    archive_bytes = b"fake-macos-app-zip-bytes"
    (build_dir / "ok-player-macos-arm64.zip").write_bytes(archive_bytes)
    digest = hashlib.sha256(archive_bytes).hexdigest()
    (build_dir / "SHA256SUMS.txt").write_text(f"{digest}  ok-player-macos-arm64.zip\n", encoding="utf-8")
    (build_dir / "source-sha.txt").write_text(source_sha + "\n", encoding="utf-8")
    (build_dir / "version.txt").write_text("0.11.0 (1.42)\n", encoding="utf-8")
    (build_dir / "signing.txt").write_text("mode=ad-hoc\n", encoding="utf-8")
    (build_dir / "tests.log").write_text("rust tests ok\n", encoding="utf-8")
    (build_dir / "swift-test.log").write_text("swift tests ok\n", encoding="utf-8")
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

    def request(path, data=None, **headers):
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
        try:
            connection.request("GET" if data is None else "POST", "/" + path, data, {"Authorization": auth, **headers})
            response = connection.getresponse()
            assert response.status in (200, 204, 206), (path, response.status)
            response.read()
        finally:
            connection.close()

    if name == "unified-jellyfin-tools":
        request(f"Videos/{movie}/Trickplay/160/0.jpg?mediaSourceId={edition}")
        for track in (0, 1):
            request(f"Videos/{movie}/{edition}/Subtitles/{track}/0/Stream.srt")
    elif name == "unified-series":
        for i, number in enumerate((4, 4, 5)):
            item, source = fixture["EPISODES"][number], fixture["EDITIONS"][number]
            request(f"Videos/{item}/stream?mediaSourceId={source}", Range="bytes=0-0")
            request(f"Shows/{fixture['SHOW']}/Episodes?startItemId={item}&limit=2&isMissing=false")
            if not i:
                request("Items?searchTerm=Midnight+Line")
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
        self.assertTrue((merged / "swift-test.log").is_file())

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
        self.assertTrue((merged / "swift-test.log").is_file())

    def test_cancelled_retry_keeps_first_diagnostics_outside_the_verdict(self):
        output = self.root / "cancelled"
        destinations = []

        def run(verifier, task, sha, archive, target):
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


class WorkflowContractTests(unittest.TestCase):
    def test_workflow_builds_once_shards_verify_and_publishes_one_final_player_artifact(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())
        jobs = workflow["jobs"]
        self.assertEqual(set(jobs), {"build", "verify", "aggregate"})
        self.assertEqual(jobs["verify"]["needs"], "build")
        self.assertFalse(jobs["verify"]["strategy"]["fail-fast"])
        self.assertEqual(set(jobs["aggregate"]["needs"]), {"build", "verify"})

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


if __name__ == "__main__":
    unittest.main()

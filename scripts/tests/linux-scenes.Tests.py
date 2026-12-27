#!/usr/bin/env python3
"""The scene harness's own checks (#739), without a display.

The one negative control of all scenes is here: a committed baseline is corrupted, and the
harness has to fail with the name of that scene. The rest proves that each kind of exact
claim goes red over a published record that breaks it.
"""
import contextlib
import copy
import importlib.util
import io
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
TABLE = ROOT / "scripts/scenes/linux.toml"
spec = importlib.util.spec_from_file_location("harness", ROOT / "scripts/scenes/harness.py")
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


WHICH = shutil.which


def desktop_tools(tool):
    """Every tool is there, but ImageMagick is the one this machine really has."""
    return WHICH(tool) or (None if tool == "magick" else tool)


def record(window="w=480 h=540", seq=1, **planes):
    lines = [f"interaction: geometry part=window reason=map seq={seq} {window} compact=0"]
    for name, (x, y, w, h) in planes.items():
        lines.append(f"interaction: geometry part={name.replace('_', '-')} reason=map seq={seq} "
                     f"local-x={x} local-y={y} w={w} h={h} x=unknown y=unknown interactive=1")
    return "\n".join(lines) + "\n"


def read(log):
    return harness.read_record(log, "interaction: geometry")


class Baselines(unittest.TestCase):
    """Finished screenshots of real scenes, judged through the real command."""

    def setUp(self):
        self.directory = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.directory)
        self.table = harness.load_table(TABLE)
        self.scenes = [scene["name"] for scene in self.table["scene"]][:2]
        self.baselines = self.directory / "baselines"
        self.out = self.directory / "out"
        self.baselines.mkdir()
        for name in self.scenes:
            committed = ROOT / self.table["reference"]["baselines"] / f"{name}.png"
            shutil.copy(committed, self.baselines)
            (self.out / name).mkdir(parents=True)
            shutil.copy(committed, self.out / name / "actual.png")
            (self.out / name / "toolkit.txt").write_text(
                self.table["reference"]["version"] + "5\n")
        self.table["reference"]["baselines"] = str(self.baselines)

    def run_harness(self, *options):
        """The command line as CI runs it; only the drawing is replaced, by its own result."""
        words = ["harness.py", "--table", str(TABLE), *options, sys.executable, str(self.out),
                 *self.scenes]
        output = io.StringIO()
        with (mock.patch.object(sys, "argv", words), contextlib.redirect_stdout(output),
              mock.patch.object(harness, "load_table", return_value=self.table),
              mock.patch.object(harness, "draw", return_value=(0, "")),
              mock.patch.object(harness.shutil, "which", desktop_tools)):
            status = harness.main()
        return status, output.getvalue()

    def corrupt(self, path):
        harness.magick("convert", path, "-fill", "red", "-draw", "rectangle 40,40 59,59", path)

    def test_unchanged_scenes_pass(self):
        status, output = self.run_harness()
        self.assertEqual(status, 0, output)
        self.assertIn("2 passed", output)

    def test_a_corrupted_baseline_fails_with_the_name_of_its_scene(self):
        good, bad = self.scenes
        self.corrupt(self.baselines / f"{bad}.png")
        status, output = self.run_harness()
        self.assertEqual(status, 1, output)
        self.assertIn(f"FAILED scenes: {bad}\n", output)
        self.assertIn("looks different from its baseline (400 pixels changed)", output)
        self.assertIn(f"PASSED    {good}", output)
        diff = self.out / bad / "diff.png"
        width, height = harness.image_size(self.out / bad / "actual.png")
        self.assertEqual(harness.image_size(diff), (3 * width + 24, height))
        self.assertFalse((self.out / good / "diff.png").exists())

    def test_a_new_look_is_accepted_by_one_command_that_shows_the_diff(self):
        for option in ("--update", "--accept"):
            with self.subTest(option):
                self.corrupt(self.baselines / f"{self.scenes[1]}.png")
                status, output = self.run_harness(option)
                self.assertEqual(status, 0, output)
                self.assertIn(f"UPDATED   {self.scenes[1]}", output)
                self.assertIn("400 pixels changed", output)
                self.assertIn("diff.png", output)
                self.assertIn(f"PASSED    {self.scenes[0]}", output)
                self.assertEqual(self.run_harness()[0], 0)

    def test_a_scene_whose_claims_failed_is_never_accepted(self):
        name = self.scenes[1]
        self.corrupt(self.baselines / f"{name}.png")
        before = (self.baselines / f"{name}.png").read_bytes()
        (self.out / name / "failure.txt").write_text("osc-pill-0 is not on screen\n")
        status, output = self.run_harness("--accept")
        self.assertEqual(status, 1)
        self.assertIn("osc-pill-0 is not on screen", output)
        self.assertEqual((self.baselines / f"{name}.png").read_bytes(), before)

    def test_another_size_is_a_difference_that_says_so(self):
        path = self.baselines / f"{self.scenes[0]}.png"
        width, height = harness.image_size(path)
        harness.magick("convert", path, "-crop", f"{width}x{height - 9}+0+0", "+repage", path)
        status, output = self.run_harness()
        self.assertEqual(status, 1)
        self.assertIn(f"the size went from {width}x{height - 9} to {width}x{height}", output)

    def test_a_scene_without_a_baseline_and_a_baseline_without_a_scene_fail(self):
        (self.baselines / f"{self.scenes[0]}.png").rename(self.baselines / "gone.png")
        status, output = self.run_harness()
        self.assertEqual(status, 1)
        self.assertIn(f"{self.scenes[0]} (0s): has no baseline", output)
        self.assertIn("no scene draws the baseline gone", output)

    def test_another_toolkit_is_refused_and_not_passed(self):
        (self.out / self.scenes[0] / "toolkit.txt").write_text("libgtk-4.so.1.2200.4\n")
        status, output = self.run_harness()
        self.assertEqual(status, 1)
        self.assertIn("drawn by libgtk-4.so.1.2200.4", output)
        self.assertEqual(self.run_harness("--geometry-only")[0], 0)

    def test_every_scene_has_a_committed_baseline(self):
        committed = {path.stem for path in (ROOT / "scripts/scenes/baselines/linux").glob("*.png")}
        self.assertEqual(committed, {scene["name"] for scene in harness.load_table(TABLE)["scene"]})


class NotReady(unittest.TestCase):
    def test_a_machine_that_is_not_ready_is_not_a_failed_scene(self):
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.object(harness, "draw", return_value=(harness.NOT_READY, "no display")), \
                mock.patch.object(harness.shutil, "which", desktop_tools), \
                mock.patch.object(sys, "argv", ["harness.py", "--table", str(TABLE),
                                                sys.executable, directory, "osc-floor"]), \
                contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(harness.main(), harness.NOT_READY)
        self.assertIn("NOT READY osc-floor", output.getvalue())


class Records(unittest.TestCase):
    def test_a_folded_control_is_gone_and_not_remembered(self):
        log = record(osc_volume_0=(300, 480, 80, 30)) + record(seq=2, osc_pill_0=(16, 470, 448, 50))
        newest = read(log)
        self.assertEqual(newest.seq, "2")
        with self.assertRaisesRegex(harness.SceneFailure, "osc-volume-0 is not on screen"):
            newest.plane("osc-volume-0")

    def test_a_pointer_sample_is_no_plane(self):
        log = record() + "interaction: geometry part=pointer reason=pointer seq=1 local-x=1 local-y=2\n"
        self.assertEqual(set(read(log).planes), {"window"})

    def test_nothing_published_is_no_record(self):
        self.assertIsNone(read("starting\n"))


class Claims(unittest.TestCase):
    def refuse(self, scene, log, message, remembered=None):
        with self.assertRaisesRegex(harness.SceneFailure, message):
            harness.check_geometry(scene, read(log), remembered or {})

    def test_a_control_past_the_window_edge(self):
        scene = {"inside": ["osc-*"]}
        harness.check_geometry(scene, read(record(osc_volume_0=(400, 480, 80, 30))), {})
        self.refuse(scene, record(osc_volume_0=(430, 480, 80, 30)), "osc-volume-0 spans 430..510")
        self.refuse(scene, record(osc_volume_0=(-9, 480, 80, 30)), "osc-volume-0 spans -9..71")
        self.refuse(scene, record(), "nothing that matches")

    def test_controls_that_share_bounds(self):
        scene = {"apart": ["osc-slot-*"]}
        harness.check_geometry(
            scene, read(record(osc_slot_0=(10, 480, 34, 34), osc_slot_1=(44, 480, 34, 34))), {})
        self.refuse(scene, record(osc_slot_0=(10, 480, 34, 34), osc_slot_1=(40, 480, 34, 34)),
                    "osc-slot-0 at 10,480 size 34x34 overlaps osc-slot-1")
        self.refuse(scene, record(osc_slot_0=(10, 480, 34, 34)), "fewer than two")

    def test_a_required_and_an_absent_plane(self):
        self.refuse({"required": ["osc-overflow-0"]}, record(), "osc-overflow-0 is not on screen")
        self.refuse({"absent": ["recent-card-4"]}, record(recent_card_4=(0, 0, 9, 9)),
                    "recent-card-4 is on screen")

    def test_an_expression_shows_the_planes_it_read(self):
        scene = {"expect": ['plane("side-panel").bottom <= plane("osc-pill-0").y']}
        apart = record(side_panel=(164, 44, 316, 420), osc_pill_0=(16, 472, 448, 50))
        harness.check_geometry(scene, read(apart), {})
        self.refuse(scene, apart.replace("h=420", "h=470"), "side-panel at 164,44 size 316x470")

    def test_what_a_step_remembered(self):
        scene = {"expect": ['window.w == before("idle").window.w']}
        idle = {"idle": read(record("w=1120 h=680"))}
        harness.check_geometry(scene, read(record("w=1120 h=680")), idle)
        self.refuse(scene, record("w=547 h=973"), "not true", idle)

    def cards(self, **moved):
        planes = {"welcome": (0, 0, 700, 800), "recent_card_0": (30, 300, 236, 170),
                  "recent_card_1": (268, 300, 236, 170), "recent_card_2": (30, 480, 236, 170),
                  "home_section_1": (30, 660, 640, 90)}
        return record("w=700 h=800", **{**planes, **moved})

    def test_a_shelf_that_is_no_grid(self):
        scene = {"grid": {"cards": "recent-card-*", "count": 3, "container": "welcome",
                          "card_width": 236, "gap": 2, "one_column_below": 640,
                          "above": "home-section-1"}}
        harness.check_geometry(scene, read(self.cards()), {})
        for moved, message in (
                ({"recent_card_1": (268, 300, 300, 170)}, "recent-card-1 is 300px wide"),
                ({"recent_card_1": (290, 300, 236, 170)}, "24px gutter"),
                ({"recent_card_2": (60, 480, 236, 170)}, "off the columns"),
                ({"recent_card_2": (30, 340, 236, 170)}, "inside the first row"),
                ({"recent_card_1": (30, 480, 236, 170)}, "1 cards side by side where 2 fit"),
                ({"home_section_1": (30, 600, 640, 90)}, "cover home-section-1"),
                ({"recent_card_3": (268, 480, 236, 170)}, "4 cards match")):
            with self.subTest(message):
                self.refuse(scene, self.cards(**moved), message)


class Logs(unittest.TestCase):
    ICON = "interaction: chrome-icon name=okp-{} source={}\n"
    THEME = "interaction: chrome-icon-theme name=OkpHostileTheme count={}\n"

    def setUp(self):
        table = harness.load_table(TABLE)
        self.scene = copy.deepcopy(
            next(scene for scene in table["scene"] if scene["name"] == "icons-hostile-theme"))
        ours = "resource:///com/befeast/okplayer/icons/a.svg"
        self.log = self.THEME.format(44) + "".join(self.ICON.format(n, ours) for n in range(44))

    def refuse(self, log, message):
        with self.assertRaisesRegex(harness.SceneFailure, message):
            harness.check_log(self.scene, log, ROOT / "scripts/scenes")

    def test_icons_of_the_desktop_theme(self):
        harness.check_log(self.scene, self.log + "looking up icon okp-edit-find-symbolic\n",
                          ROOT / "scripts/scenes")
        self.refuse(self.log.replace("resource:///com/befeast", "file:///usr/share", 1), "lack")
        self.refuse(self.log.replace("OkpHostileTheme", "Adwaita"), "lack name=OkpHostileTheme")
        self.refuse(self.log.replace("count=44", "count=45"), "declared")
        self.refuse(self.log + "looking up icon edit-find-symbolic\n", "edit-find-symbolic")
        self.refuse(self.log + "looking up icon image-missing\n", "image-missing")
        self.refuse("".join(self.log.splitlines(True)[:-1]), "43 lines")


class Tables(unittest.TestCase):
    def test_a_misspelt_row_is_refused_before_anything_is_drawn(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "table.toml"
            for wrong, message in (('surface = "settings"', 'surface = "setings"'),
                                   ('screen = "1920x1080"', 'scren = "1920x1080"'),
                                   ("click = [90, 302]", "clik = [90, 302]"),
                                   ('fixtures = ["clips"]', 'fixtures = ["clip"]')):
                path.write_text(TABLE.read_text().replace(wrong, message, 1))
                with self.subTest(message), self.assertRaises(SystemExit):
                    harness.load_table(path)


if __name__ == "__main__":
    unittest.main()

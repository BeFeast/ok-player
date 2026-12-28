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
import json
from pathlib import Path
import shutil
import subprocess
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
        self.scenes = ["osc-smallest-desktop", "osc-beside-side-panel"]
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
            harness.write_verdict({"name": name}, self.out / name, 0, "")
        self.table["reference"]["baselines"] = str(self.baselines)

    def run_harness(self, *options, drawn=(0, "")):
        """The command line as CI runs it; only the drawing is replaced, by its own result."""
        words = ["harness.py", "--table", str(TABLE), *options, sys.executable, str(self.out),
                 *self.scenes]
        output = io.StringIO()
        with (mock.patch.object(sys, "argv", words), contextlib.redirect_stdout(output),
              mock.patch.object(harness, "load_table", return_value=self.table),
              mock.patch.object(harness, "draw", return_value=drawn),
              mock.patch.object(harness.shutil, "which", desktop_tools)):
            status = harness.main()
        return status, output.getvalue()

    def corrupt(self, path):
        harness.magick("convert", path, "+antialias", "-fill", "red", "-draw", "rectangle 40,40 59,59", path)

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
        self.assertIn("looks different from its baseline (40", output)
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
                self.assertRegex(output, r"40\d pixels changed")
                self.assertIn("diff.png", output)
                self.assertIn(f"PASSED    {self.scenes[0]}", output)
                self.assertEqual(self.run_harness()[0], 0)

    def test_a_scene_whose_claims_failed_is_never_accepted(self):
        name = self.scenes[1]
        self.corrupt(self.baselines / f"{name}.png")
        before = (self.baselines / f"{name}.png").read_bytes()
        for option in ("--update", "--accept"):
            with self.subTest(option):
                # --accept reads the verdict that the failed --update run left.
                status, output = self.run_harness(option, drawn=(1, "osc-pill-0 is not on screen"))
                self.assertEqual(status, 1)
                self.assertIn("osc-pill-0 is not on screen", output)
                self.assertEqual((self.baselines / f"{name}.png").read_bytes(), before)

    def test_a_scene_whose_claims_failed_still_shows_its_image_diff(self):
        name = self.scenes[1]
        self.corrupt(self.baselines / f"{name}.png")
        status, output = self.run_harness(drawn=(1, "osc-pill-0 is not on screen"))
        self.assertEqual(status, 1)
        line, = [line for line in output.splitlines() if line.startswith(f"FAILED    {name}")]
        self.assertIn("osc-pill-0 is not on screen; looks different from its baseline (40", line)
        self.assertTrue((self.out / name / "diff.png").exists())
        # The scene that still looks right reports its claim alone.
        self.assertRegex(output, rf"(?m)^FAILED    {self.scenes[0]} \(\d+s\): osc-pill-0 is not on screen\n")

    def test_only_a_complete_run_that_passed_proves_a_screenshot(self):
        name = self.scenes[1]
        self.corrupt(self.baselines / f"{name}.png")
        before = (self.baselines / f"{name}.png").read_bytes()
        path = self.out / name / "verdict.json"
        proof = json.loads(path.read_text())
        for text, message in (
                (None, "verdict.json is missing"),
                ("{", "verdict.json is missing or unreadable"),
                ("[]", "not about this scene"),
                ({**proof, "scene": "another"}, "not about this scene"),
                ({**proof, "checks_passed": False, "exit": 1}, "its checks did not pass"),
                ({**proof, "exit": 1}, "its checks did not pass"),
                ({"scene": name, "command_status": 1, "status": "fail"}, "checks did not pass"),
                ({**proof, "screenshot_sha256": "0" * 64}, "not the screenshot"),
                ({**proof, "screenshot_sha256": None}, "not the screenshot")):
            with self.subTest(message=message, text=text):
                path.unlink(missing_ok=True)
                if text is not None:
                    path.write_text(text if isinstance(text, str) else json.dumps(text))
                status, output = self.run_harness("--accept")
                self.assertEqual(status, 1, output)
                self.assertIn(message, output)
                self.assertEqual((self.baselines / f"{name}.png").read_bytes(), before)

    def test_a_missing_screenshot_is_not_accepted(self):
        (self.out / self.scenes[0] / "actual.png").unlink()
        status, output = self.run_harness("--accept")
        self.assertEqual(status, 1)
        self.assertIn("there is no screenshot of it", output)

    def test_a_broken_artifact_fails_its_scene_and_not_the_rest(self):
        broken, good = self.scenes
        path, proof = self.out / broken / "actual.png", self.out / broken / "verdict.json"
        picture, verdict = path.read_bytes(), json.loads(proof.read_text())
        verdict.pop("screenshot_sha256")

        def lay(image, text):
            for target, content in ((path, image), (proof, text)):
                target.unlink(missing_ok=True)
                if content is not None:
                    target.write_bytes(content)

        for image, text, message in (
                (b"not a png", None, "verdict.json is missing"),
                (picture[:400], None, "verdict.json is missing"),
                (b"", None, "verdict.json is missing"),
                (None, json.dumps(verdict).encode(), "there is no screenshot of it"),
                (picture, json.dumps(verdict).encode(), "not the screenshot"),
                (None, None, "verdict.json is missing")):
            with self.subTest(image=image and image[:9], message=message):
                lay(image, text)
                status, output = self.run_harness("--accept")
                self.assertEqual(status, 1, output)
                self.assertRegex(output, f"FAILED    {broken} .*{message}")
                self.assertIn(f"PASSED    {good}", output)
        # Even a verdict for exactly these bytes makes no picture of them.
        lay(b"not a png", None)
        harness.write_verdict({"name": broken}, self.out / broken, 0, "")
        status, output = self.run_harness("--accept")
        self.assertEqual(status, 1, output)
        self.assertRegex(output, f"FAILED    {broken} .*could not be compared")
        self.assertIn(f"PASSED    {good}", output)

    def test_accepting_needs_no_display_tools(self):
        desktop = ("Xvfb", "xfwm4", "xdotool", "xprop", "ffmpeg", "gdbus", "import")
        with mock.patch(f"{__name__}.desktop_tools",
                        side_effect=lambda tool: None if tool in desktop else WHICH(tool)):
            self.assertEqual(self.run_harness("--accept")[0], 0)
            with contextlib.redirect_stderr(io.StringIO()) as error:
                self.assertEqual(self.run_harness()[0], 127)
        self.assertIn("xfwm4", error.getvalue())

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
        self.assertRegex(output, rf"(?m)^FAILED    {self.scenes[0]} \(\d+s\): has no baseline\n")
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
            (Path(directory) / "osc-floor").mkdir()
            self.assertEqual(harness.main(), harness.NOT_READY)
        self.assertIn("NOT READY osc-floor", output.getvalue())

    def test_only_the_scene_the_machine_was_not_ready_for_is_drawn_again(self):
        table, scene = harness.load_table(TABLE), {"name": "osc-floor"}
        for second, verdict in (((0, ""), "passed"), ((1, "broken"), "failed"),
                                ((harness.NOT_READY, "no display"), "not ready")):
            with self.subTest(verdict), tempfile.TemporaryDirectory() as directory:
                (Path(directory) / "osc-floor").mkdir()
                arguments = mock.Mock(out=Path(directory), accept=False, geometry_only=True)
                with mock.patch.object(harness, "draw", side_effect=[
                        (harness.NOT_READY, "no display"), second]) as drawn, \
                        contextlib.redirect_stdout(io.StringIO()) as output:
                    self.assertEqual(harness.judge(table, arguments, scene)[0], verdict)
                self.assertEqual(drawn.call_count, 2)
                self.assertIn("NOT READY osc-floor, once more: no display", output.getvalue())
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "osc-floor").mkdir()
            arguments = mock.Mock(out=Path(directory), accept=False, geometry_only=True)
            with mock.patch.object(harness, "draw", return_value=(1, "broken")) as drawn:
                self.assertEqual(harness.judge(table, arguments, scene), ("failed", "broken"))
            self.assertEqual(drawn.call_count, 1)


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

    def test_a_line_that_is_still_being_written_is_not_read(self):
        log = record() + "interaction: geometry part=welcome reason=map seq=1 local-x=0.0 local-y=0.0 w=12"
        self.assertEqual(set(read(log).planes), {"window"})
        self.assertEqual(read(log + "80.0 h=800.0\n").plane("welcome").w, 1280)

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
        planes = {"welcome": (0, 0, 700, 800), "idle_shelf_0": (30, 300, 474, 350),
                  "recent_card_0": (30, 300, 236, 170),
                  "recent_card_1": (268, 300, 236, 170), "recent_card_2": (30, 480, 236, 170),
                  "home_section_1": (30, 660, 640, 90)}
        return record("w=700 h=800", **{**planes, **moved})

    def test_a_shelf_that_is_no_grid(self):
        scene = {"grid": {"cards": "recent-card-*", "count": 3, "container": "welcome",
                          "card_width": 236, "gap": 2, "fluid_below": 640,
                          "shelf": "idle-shelf-0", "above": "home-section-1"}}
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


    def test_a_narrow_shelf_uses_the_room_it_has(self):
        scene = {"grid": {"cards": "recent-card-*", "count": 2, "container": "welcome",
                          "card_width": 236, "gap": 2, "fluid_below": 640,
                          "shelf": "idle-shelf-0", "above": "home-section-1"}}

        def page(shelf, *cards):
            return record("w=547 h=700", welcome=(0, 0, 547, 700), idle_shelf_0=shelf,
                          home_section_1=(20, 660, 507, 90),
                          **{f"recent_card_{n}": card for n, card in enumerate(cards)})

        harness.check_geometry(
            scene, read(page((20, 300, 507, 200), (20, 300, 507, 64), (20, 366, 507, 64))), {})
        harness.check_geometry(
            scene, read(page((20, 300, 507, 200), (20, 300, 150, 64), (172, 300, 150, 64))), {})
        # Cards of 150px in one column leave room for more, however the shelf is measured:
        # as wide as the page, or shrunk around the one card.
        for shelf in ((20, 300, 507, 200), (20, 300, 150, 200)):
            with self.subTest(shelf):
                self.refuse(scene, page(shelf, (20, 300, 150, 64), (20, 366, 150, 64)),
                            "1 cards side by side where 2 fit in 507px")


class Steps(unittest.TestCase):
    """A real row of the table walked over records written here instead of by the player."""

    def stage(self, directory, **after_portrait):
        """(table, scene, a stage that plays the row without a player)"""
        table = harness.load_table(TABLE)
        scene, = [row for row in table["scene"] if row["name"] == "idle-after-playback"]
        home = {"welcome": (0, 0, 1280, 800), "idle_shelf_0": (20, 500, 950, 170),
                "idle_footer_0": (0, 0, 1280, 52), "idle_footer_button_0": (1100, 9, 34, 34),
                "recent_card_0": (20, 500, 236, 170), "recents_more_0": (1180, 470, 80, 20)}

        class Walk(harness.Stage):
            opened = 0
            playing = False

            def record(self):
                if self.playing:
                    return read(record("w=547 h=972"))
                moved = after_portrait if self.opened == 1 else {}
                return read(record("w=1280 h=800", **{**home, **moved}))

            settled = record

            def step_open(self, _):
                self.opened, self.playing = self.opened + 1, True

            def step_key(self, _):
                self.playing = False

            def step_plane(self, _):
                pass

            step_until = step_sleep = step_plane

            def start(self):
                pass

            def alive(self):
                return True

            def capture(self, path):
                path.write_text(f"the window after clip {self.opened}")

        return table, scene, Walk

    def play(self, directory, **after_portrait):
        table, scene, walk = self.stage(directory, **after_portrait)
        with mock.patch.object(harness, "run"), mock.patch.object(harness, "Stage", walk):
            harness.play_scene(table, scene, "player", directory)

    def test_a_claim_that_breaks_on_the_way_leaves_the_window_as_it_was(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            with self.assertRaisesRegex(harness.SceneFailure, "idle-footer-button-0 spans"):
                self.play(directory, idle_footer_button_0=(1266, 9, 34, 34))
            self.assertEqual((directory / "actual.png").read_text(), "the window after clip 1")
            self.assertIn("idle-footer-button-0 at 1266,9", (directory / "geometry.txt").read_text())

    def test_what_is_not_published_yet_is_waited_for(self):
        table, scene, _ = self.stage(Path("."))
        stage = harness.Stage(table, scene, "player", Path("."))
        moments = [None, read(record()), read(record(welcome=(0, 0, 480, 540)).replace(
            " interactive=1", "")), read(record(welcome=(0, 0, 480, 540)))]
        with mock.patch.object(stage, "alive", return_value=True), \
                mock.patch.object(harness.time, "sleep"), \
                mock.patch.object(stage, "record", side_effect=moments) as asked:
            stage.step_until('plane("welcome")["interactive"] == 1')
        self.assertEqual(asked.call_count, 4)
        with mock.patch.object(stage, "alive", return_value=True), \
                mock.patch.object(harness.time, "sleep"), \
                mock.patch.object(harness.time, "monotonic", side_effect=range(100)), \
                mock.patch.object(stage, "record", return_value=read(record())):
            with self.assertRaisesRegex(harness.SceneFailure, "waited 30s for plane"):
                stage.step_until('plane("welcome")["interactive"] == 1')

    def test_a_scene_sees_its_files_under_one_path_wherever_the_results_go(self):
        table = harness.load_table(TABLE)
        scene, = [row for row in table["scene"] if row["name"] == "home-shelf-default"]
        for folder in ("tmp", "Documents"):
            with self.subTest(folder), tempfile.TemporaryDirectory() as name:
                out, calls = Path(name) / folder, []

                def call(words, **_):
                    calls.append(list(map(str, words)))
                    # What a fixture writes there is a result.
                    (Path(calls[-1][-1]) / "left.txt").write_text("here")
                    return subprocess.CompletedProcess(words, 0, "", "")

                arguments = mock.Mock(table=TABLE, binary="player", out=out)
                with mock.patch.object(harness.subprocess, "run", side_effect=call):
                    self.assertEqual(
                        harness.draw(table, arguments, scene, out / "home-shelf-default"), (0, ""))
                self.assertEqual((out / "home-shelf-default/left.txt").read_text(), "here")
                for words in calls:  # the fixture and the scene itself
                    self.assertRegex(words[-1], r"^/dev/shm/scene-[^/]+/scene$")
                    self.assertFalse(Path(words[-1]).exists(), "the path is gone afterwards")

    def walk(self, **after_portrait):
        with tempfile.TemporaryDirectory() as directory:
            self.play(Path(directory), **after_portrait)

    def test_a_control_cut_off_only_after_the_portrait_clip(self):
        self.walk()
        with self.assertRaisesRegex(harness.SceneFailure, "idle-footer-button-0 spans 1266..1300"):
            self.walk(idle_footer_button_0=(1266, 9, 34, 34))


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

#!/usr/bin/env python3
"""Draw the scenes of a table and hold each one against its committed baseline (#739).

A scene is a row of data: a surface, a window size, a scale, a media fixture and the steps
that reach a state. For each one this program starts the application on a display of its
own, walks the steps, checks what must be exact against the geometry the application
publishes about itself, and compares one screenshot with the baseline of that name.

Nothing here knows the application: names, environment, fixtures and record formats are in
the table. README.md next to this file explains the table and the commands.
"""
import argparse
import fnmatch
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parents[2]
# The machine was not ready, so nothing is known about the scene. Callers run it again.
NOT_READY = int(os.environ.get("OKP_SESSION_INFRA_EXIT_CODE", "75"))
SCENE_KEYS = {
    "name", "about", "surface", "screen", "size", "scale", "fixtures", "env", "args", "steps",
    "pointer", "mask", "required", "absent", "inside", "apart", "expect", "grid", "log_absent",
    "log_every", "log_words_absent", "allowed_pixels"}


class SceneFailure(Exception):
    """The scene is not what its row or its baseline says."""


class NotReady(Exception):
    """The machine, not the application, stopped the scene."""


# --- What the application publishes about itself ------------------------------------------

class Plane:
    """One published rectangle, window-local, in logical pixels."""

    def __init__(self, name, fields):
        self.name, self.fields = name, fields
        self.x = self._number("local-x", self._number("x", 0.0))
        self.y = self._number("local-y", self._number("y", 0.0))
        self.w, self.h = self._number("w", 0.0), self._number("h", 0.0)
        self.right, self.bottom = self.x + self.w, self.y + self.h
        self.center_x, self.center_y = self.x + self.w / 2, self.y + self.h / 2

    def _number(self, key, default=None):
        try:
            return float(self.fields[key])
        except (KeyError, ValueError):
            return default

    def __getitem__(self, key):
        number = self._number(key)
        return self.fields[key] if number is None else number

    def __str__(self):
        return f"{self.name} at {self.x:g},{self.y:g} size {self.w:g}x{self.h:g}"


class Record:
    """The newest complete record: a plane that is gone from the screen is not in it."""

    def __init__(self, seq, planes):
        self.seq, self.planes = seq, planes

    @property
    def window(self):
        return self.planes["window"]

    def matching(self, *patterns):
        return [plane for name, plane in self.planes.items()
                if any(fnmatch.fnmatchcase(name, pattern) for pattern in patterns)]

    def plane(self, name):
        if name not in self.planes:
            raise SceneFailure(f"{name} is not on screen")
        return self.planes[name]

    def __str__(self):
        return "\n".join(f"  {plane}" for plane in self.planes.values())


def read_record(log, prefix):
    """The record with the newest sequence number, or None before the first one."""
    records, seq = {}, None
    # The last line may still be on its way.
    for line in log[:log.rfind("\n") + 1].splitlines():
        if not line.startswith(prefix + " part="):
            continue
        fields = dict(token.split("=", 1) for token in line.split() if "=" in token)
        name = fields.get("part")
        if name == "pointer" or "seq" not in fields:
            continue
        if name == "window":
            seq = fields["seq"]
            records = {}
        if fields["seq"] == seq:
            records[name] = Plane(name, fields)
    return Record(seq, records) if seq is not None else None


# --- The exact half: geometry and log ------------------------------------------------------

def check_grid(record, grid):
    """Cards of one width on the rows and columns of one grid, as many side by side as fit."""
    cards = record.matching(grid["cards"])
    if len(cards) != grid["count"]:
        raise SceneFailure(f"{len(cards)} cards match {grid['cards']} instead of {grid['count']}")
    first, container = cards[0], record.plane(grid["container"])
    for card in cards:
        if abs(card.w - first.w) > 1:
            raise SceneFailure(f"{card.name} is {card.w:g}px wide but {first.name} is {first.w:g}px")
    columns = [card.x for card in cards if abs(card.y - first.y) <= 0.5]
    for card in cards:
        if abs(card.y - first.y) <= 0.5:
            continue
        if card.y < first.bottom - 0.5:
            raise SceneFailure(f"{card.name} sits inside the first row")
        if all(abs(card.x - column) > 1 for column in columns):
            raise SceneFailure(f"{card.name} starts at x={card.x:g}, off the columns {columns}")
    for left, right in zip(columns, columns[1:]):
        gutter = right - left - first.w
        if abs(gutter - grid["gap"]) > 2:
            raise SceneFailure(f"a {gutter:g}px gutter between cards instead of {grid['gap']}px")
    if container.w >= grid["fluid_below"] and abs(first.w - grid["card_width"]) > 1:
        raise SceneFailure(f"the cards are {first.w:g}px wide instead of {grid['card_width']}px")
    # The room is the wider of two: the container without its margins, because the shelf can
    # shrink around one card, and the shelf, because cards that fill nothing look like margin.
    # What fits is counted with the cards as they are, at every width.
    margin = min(card.x for card in cards) - container.x
    room = max(container.w - 2 * margin, record.plane(grid["shelf"]).w)
    fitting = min(len(cards), int((room + grid["gap"] + 0.5) // (first.w + grid["gap"])))
    if len(columns) != fitting:
        raise SceneFailure(f"{len(columns)} cards side by side where {fitting} fit in {room:g}px")
    if margin < 0 or max(card.right for card in cards) > container.right + 0.5:
        raise SceneFailure(f"the cards leave {container}")
    below = record.plane(grid["above"])
    if max(card.bottom for card in cards) > below.y + 0.5:
        raise SceneFailure(f"the cards end at {max(card.bottom for card in cards):g} and cover {below}")


def evaluate(expression, record, remembered=None):
    """An expression of the table. It is code of this repository, reviewed like the rest."""
    names = {"window": record.window, "plane": record.plane, "planes": record.matching,
             "before": lambda name: remembered[name],
             "abs": abs, "min": min, "max": max, "len": len, "all": all, "any": any}
    return eval(expression, {"__builtins__": {}, **names})  # noqa: S307


def holds_yet(expression, record):
    """The expression while the application is still at it: what is not there yet is no answer."""
    try:
        return record is not None and evaluate(expression, record)
    except (SceneFailure, KeyError):
        return False


def check_geometry(scene, record, remembered):
    """Everything the row states exactly. Reads published rectangles, never pixels."""
    for name in scene.get("required", []):
        record.plane(name)
    for pattern in scene.get("absent", []):
        if found := record.matching(pattern):
            raise SceneFailure(f"{found[0].name} is on screen")
    for pattern in scene.get("inside", []):
        found = record.matching(pattern)
        if not found:
            raise SceneFailure(f"nothing that matches {pattern} is on screen")
        for plane in found:
            # One pixel absorbs the rounding of the published rectangles.
            if plane.x < -1 or plane.right > record.window.w + 1:
                raise SceneFailure(f"{plane.name} spans {plane.x:g}..{plane.right:g} outside a "
                                   f"{record.window.w:g}px window")
    for pattern in scene.get("apart", []):
        found = record.matching(pattern)
        if len(found) < 2:
            raise SceneFailure(f"fewer than two planes match {pattern}")
        for index, one in enumerate(found):
            for other in found[index + 1:]:
                if (min(one.right, other.right) - max(one.x, other.x) > 0.5
                        and min(one.bottom, other.bottom) - max(one.y, other.y) > 0.5):
                    raise SceneFailure(f"{one} overlaps {other}")
    for expression in scene.get("expect", []):
        if not evaluate(expression, record, remembered):
            words = sorted(set(re.findall(r'plane\("([^"]+)"\)', expression)))
            shown = "; ".join([str(record.window), *(str(record.plane(word)) for word in words)])
            raise SceneFailure(f"not true: {expression} ({shown})")
    if "grid" in scene:
        check_grid(record, scene["grid"])


def check_log(scene, log, directory):
    """What the application said about itself besides its rectangles."""
    for pattern in scene.get("log_absent", []):
        if found := re.search(f"^.*(?:{pattern}).*$", log, re.MULTILINE):
            raise SceneFailure(f"the log says: {found[0]}")
    for rule in scene.get("log_every", []):
        lines = [line for line in log.splitlines() if re.search(rule["line"], line)]
        if len(lines) < rule["at_least"]:
            raise SceneFailure(f"{len(lines)} lines match {rule['line']} instead of "
                               f"at least {rule['at_least']}")
        if wrong := [line for line in lines if not re.search(rule["match"], line)]:
            raise SceneFailure(f"{len(wrong)} lines lack {rule['match']}: {wrong[0]}")
        declared = re.findall(rule["count"], log) if "count" in rule else []
        if "count" in rule and (not declared or int(declared[-1]) != len(lines)):
            raise SceneFailure(f"{len(lines)} lines match {rule['line']}, declared {declared}")
    for rule in scene.get("log_words_absent", []):
        words = set((directory / rule["file"]).read_text().split())
        if found := sorted(words & set(re.findall(rule["word"], log))):
            raise SceneFailure(f"the log asks for {', '.join(found)}")


# --- The drawn half: one screenshot against one baseline ------------------------------------

def magick(tool, *arguments, check=True):
    """ImageMagick 7 has one program; 6, which Ubuntu 24.04 ships, has one per tool."""
    command = ["magick", tool] if shutil.which("magick") else [tool]
    result = subprocess.run([*command, *map(str, arguments)], text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if check and result.returncode:
        raise NotReady(f"{' '.join(command)} failed: {result.stderr.strip()}")
    return result


def image_size(path):
    size = magick("identify", "-format", "%w %h", path).stdout.split()
    if len(size) != 2:
        raise NotReady(f"{path.name} is not one image")
    return tuple(map(int, size))


def changed_pixels(baseline, actual, highlight, fuzz):
    """How many pixels differ, on a canvas that holds both; None when they have no shape."""
    sizes = [image_size(baseline), image_size(actual)]
    canvas = f"{max(w for w, _ in sizes)}x{max(h for _, h in sizes)}"
    fitted = [highlight.with_name(f"{highlight.stem}-{side}.png") for side in ("a", "b")]
    # A size that changed shows as a block of the other image's own padding colour.
    for source, target, colour in zip((baseline, actual), fitted, ("magenta", "cyan")):
        magick("convert", source, "-background", colour, "-extent", canvas, target)
    result = magick("compare", "-metric", "AE", "-fuzz", fuzz, "-highlight-color", "red",
                    *fitted, highlight, check=False)
    for path in fitted:
        path.unlink()
    if result.returncode not in (0, 1):
        raise NotReady(f"compare failed: {result.stderr.strip()}")
    return int(float(result.stderr.split()[0]))


def compare_scene(scene, baseline, actual, diff, defaults):
    """None when the scene looks like its baseline, else what a reader needs to know.

    A mismatch leaves `diff`: baseline, this run, and the changed pixels in red.
    """
    diff.unlink(missing_ok=True)
    if not baseline.exists():
        return "has no baseline"
    highlight = diff.with_name("highlight.png")
    pixels = changed_pixels(baseline, actual, highlight, defaults["fuzz"])
    if pixels <= scene.get("allowed_pixels", defaults["allowed_pixels"]):
        highlight.unlink()
        return None
    magick("convert", "-background", "#808080", baseline, "(", "-size", "12x1", "xc:#808080", ")",
           actual, "(", "-size", "12x1", "xc:#808080", ")", highlight, "+append", diff)
    highlight.unlink()
    (before_w, before_h), (now_w, now_h) = image_size(baseline), image_size(actual)
    size = "" if (before_w, before_h) == (now_w, now_h) else \
        f", and the size went from {before_w}x{before_h} to {now_w}x{now_h}"
    return f"looks different from its baseline ({pixels} pixels changed{size})"


# --- One scene, on its own display ----------------------------------------------------------

def wait_until(what, seconds, condition, alive=lambda: True):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if value := condition():
            return value
        if not alive():
            raise SceneFailure(f"the application exited while waiting for {what}")
        time.sleep(0.1)
    raise SceneFailure(f"waited {seconds:g}s for {what}")


def run(*command, check=True):
    result = subprocess.run([str(word) for word in command], text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if check and result.returncode:
        raise SceneFailure(f"{command[0]} {command[1]} failed: {result.stderr.strip()}")
    return result.stdout


class Stage:
    """The application of one scene, running on the display this process was given."""

    def __init__(self, table, scene, binary, directory):
        self.app, self.scene, self.directory = table["app"], scene, directory
        self.surface = table["surface"][scene["surface"]]
        self.scale, self.remembered = scene.get("scale", 1), {}
        self.log_path = directory / "app.log"
        self.process = self.window = None
        self.binary, self.table = binary, table

    # Published state

    def log(self):
        return self.log_path.read_text(errors="replace") if self.log_path.exists() else ""

    def record(self):
        return read_record(self.log(), self.surface["record"])

    def alive(self):
        return self.process.poll() is None

    def wait(self, what, condition, seconds=60):
        return wait_until(what, seconds, condition, self.alive)

    def settled(self):
        """The record, once it has not changed for a while: only a change is published."""
        last, since = None, time.monotonic()

        def steady():
            nonlocal last, since
            record = self.record()
            seq = record and record.seq
            if seq != last or not record:
                last, since = seq, time.monotonic()
                return None
            return record if time.monotonic() - since >= self.app["settle_seconds"] else None

        return self.wait("the layout to settle", steady, 40)

    # Starting

    def start(self):
        environment = {**os.environ, **self.app["env"], **self.surface.get("env", {}),
                       **self.scene.get("env", {})}
        for name in ("state", "config", "cache", "data"):
            path = self.directory / name
            path.mkdir(exist_ok=True)
            environment[f"XDG_{name.upper()}_HOME"] = str(path)
        environment["GDK_SCALE"] = str(self.scale)
        environment["FONTCONFIG_FILE"] = str(self._fonts())
        for version in ("gtk-3.0", "gtk-4.0"):
            settings = self.directory / "config" / version / "settings.ini"
            settings.parent.mkdir(exist_ok=True)
            # A fixture that selects an icon theme has written the header already.
            text = settings.read_text() if settings.exists() else "[Settings]\n"
            settings.write_text(text + "gtk-enable-animations=0\ngtk-cursor-blink=0\n")
        environment = {key: str(value).replace("{scene}", str(self.directory))
                       for key, value in environment.items()}
        arguments = [word.replace("{scene}", str(self.directory))
                     for word in self.scene.get("args", [])]
        self._window_manager()
        with open(self.log_path, "wb") as log:
            self.process = subprocess.Popen([self.binary, *arguments], env=environment,
                                            stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        self.window = self.wait("the window", self._find_window)
        run("xdotool", "windowactivate", self.window, check=False)
        self.wait("the first geometry record", self.record)
        self._check_reference()
        if "size" in self.scene:
            self.step_resize(self.scene["size"])

    def _fonts(self):
        """One font family and one way to draw it, whatever the machine has installed."""
        directories = self.app["fonts"]
        if missing := [path for path in directories if not Path(path).is_dir()]:
            raise NotReady(f"no fonts in {missing[0]}")
        path = self.directory / "fonts.conf"
        rules = "".join(f'<edit name="{name}" mode="assign">{value}</edit>' for name, value in (
            ("antialias", "<bool>true</bool>"), ("hinting", "<bool>false</bool>"),
            ("autohint", "<bool>false</bool>"), ("rgba", "<const>none</const>"),
            ("hintstyle", "<const>hintnone</const>"), ("lcdfilter", "<const>lcdnone</const>")))
        path.write_text(
            '<?xml version="1.0"?><!DOCTYPE fontconfig SYSTEM "fonts.dtd"><fontconfig>'
            + "".join(f"<dir>{directory}</dir>" for directory in directories)
            + f"<cachedir>{self.directory}/cache/fontconfig</cachedir>"
            + f'<match target="font">{rules}</match><match target="pattern">{rules}</match>'
            + "</fontconfig>\n")
        return path

    def _window_manager(self):
        with open(self.directory / "window-manager.log", "wb") as log:
            subprocess.Popen(self.app["window_manager"], stdout=log, stderr=log,
                             stdin=subprocess.DEVNULL)
        for _ in range(600):
            state = run("xprop", "-root", "_NET_SUPPORTING_WM_CHECK", check=False)
            if "window id" in state:
                return
            time.sleep(0.05)
        raise NotReady("the window manager did not become ready")

    def _find_window(self):
        for window in run("xdotool", "search", "--onlyvisible", "--name",
                          self.surface["title"], check=False).split():
            info = run("xwininfo", "-id", window, check=False)
            width = re.search(r"Width: (\d+)", info)
            if width and int(width[1]) > 1 and "IsViewable" in info:
                return window
        return None

    def _check_reference(self):
        """Pixels are comparable only when the same toolkit drew them."""
        reference = self.table["reference"]
        maps = Path(f"/proc/{self.process.pid}/maps").read_text()
        found = re.search(reference["loaded"], maps)
        (self.directory / "toolkit.txt").write_text(f"{found[1] if found else 'unknown'}\n")

    # Steps: how a scene reaches its state

    def step_resize(self, size, exact=True):
        # A zero keeps the side as it is.
        now = self.record().window
        width, height = size[0] or round(now.w), size[1] or round(now.h)
        run("xdotool", "windowsize", self.window, width * self.scale, height * self.scale)

        def reached():
            window = self.record().window
            return abs(window.w - width) < 1 and abs(window.h - height) < 1

        if exact:
            self.wait(f"a {width}x{height} window", reached, 30)
        self.settled()

    def step_resize_to_floor(self, floor):
        """The narrowest the surface can be is what it insists on when asked for less."""
        before = self.record().seq
        run("xdotool", "windowsize", self.window, 120 * self.scale, floor["height"] * self.scale)
        try:
            self.wait("the window to shrink", lambda: self.record().seq != before, 20)
        except SceneFailure:
            if not self.alive():
                raise
        width = math.ceil(self.settled().plane(floor["plane"]).w) + 2 * floor["margin"]
        if width > floor["at_most"]:
            raise SceneFailure(f"cannot be narrower than {width}px; {floor['at_most']}px must fit")
        self.step_resize([width, floor["height"]])

    def step_open(self, media):
        """Hand a file to the running application and wait until it plays, fitted."""
        rules = self.app["open"]
        log = self.log()
        loaded, fitted = (len(re.findall(rules[key], log)) for key in ("loaded", "fitted"))
        path = self.directory / media
        self.wait("the remote control", lambda: subprocess.run(
            ["gdbus", "introspect", "--session", *rules["object"]],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0)
        run("gdbus", "call", "--session", *rules["object"], "--method", rules["method"],
            path.as_uri())
        self.wait(f"{media} to load", lambda: len(re.findall(rules["loaded"], self.log())) > loaded)
        self.wait("the window to fit it",
                  lambda: len(re.findall(rules["fitted"], self.log())) > fitted)

        def reached():
            width, height = map(float, re.findall(rules["fitted"], self.log())[-1])
            window = self.record().window
            return abs(window.w - width) <= 2 and abs(window.h - height) <= 2

        self.wait("the fitted size", reached)
        self.settled()

    def step_call(self, call):
        """One method of the application's session bus object."""
        run("gdbus", "call", "--session", *self.app["open"]["object"], "--method", *call)

    def step_key(self, key):
        run("xdotool", "windowactivate", self.window, check=False)
        run("xdotool", "key", "--clearmodifiers", key)

    def step_click(self, point):
        run("xdotool", "mousemove", "--window", self.window,
            *(value * self.scale for value in point), "click", 1)

    def step_pointer(self, point):
        run("xdotool", "mousemove", "--window", self.window,
            *(value * self.scale for value in point))

    def step_plane(self, name):
        self.wait(f"{name} on screen", lambda: name in self.record().planes)

    def step_log(self, pattern):
        self.wait(f"the log to say {pattern}", lambda: re.search(pattern, self.log(), re.MULTILINE))

    def step_until(self, expression):
        self.wait(expression, lambda: holds_yet(expression, self.record()), 30)

    def step_sleep(self, seconds):
        """For what ends without a word, and only that."""
        time.sleep(seconds)

    def step_settle(self, _):
        self.settled()

    def step_check(self, _):
        """Everything the row states exactly, already here and not only at the end."""
        check_geometry(self.scene, self.settled(), self.remembered)

    def step_remember(self, name):
        self.remembered[name] = self.settled()

    def walk(self):
        for step in self.scene.get("steps", []):
            (name, value), = step.items()
            getattr(self, f"step_{name}")(value)
        self.rest_pointer()
        return self.settled()

    def rest_pointer(self):
        # The pointer rests where the row says, or away from the window: a hover is a state.
        if "pointer" in self.scene:
            self.step_pointer(self.scene["pointer"])
        else:
            run("xdotool", "mousemove", 0, 0)

    # The screenshot

    def capture(self, path):
        """The window once it is painted and two captures in a row are the same."""
        sample, previous = path.with_name("sample.png"), None
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            run("import", "-window", self.window, "-strip", sample)
            colours, signature = magick("identify", "-format", "%k %#", sample).stdout.split()
            if int(colours) > 16 and signature == previous:
                self._mask(sample, path)
                sample.unlink()
                return
            previous = signature
            if not self.alive():
                raise SceneFailure("the application exited before it was captured")
            time.sleep(0.4)
        raise SceneFailure("the window never showed one steady picture")

    def _mask(self, source, target):
        """Paint over what differs from build to build, found by its published rectangle."""
        record, boxes = self.record(), []
        for pattern in self.scene.get("mask", []):
            planes = record.matching(pattern)
            if not planes:
                raise SceneFailure(f"nothing that matches the mask {pattern} is on screen")
            boxes += [(math.floor(p.x), math.floor(p.y), math.ceil(p.right), math.ceil(p.bottom))
                      for p in planes]
        drawing = [word for box in boxes for word in (
            "-draw", "rectangle {},{} {},{}".format(*(value * self.scale for value in box)))]
        magick("convert", source, "-alpha", "off", "-fill", "#808080", *drawing, "-strip",
               "-define", "png:exclude-chunks=date,time", "-define", "png:compression-level=9",
               target)


def play_scene(table, scene, binary, directory):
    """Runs inside the scene's own display and bus. Leaves actual.png and geometry.txt."""
    stage, problems = Stage(table, scene, binary, directory), []

    def walk():
        try:
            record = stage.walk()
        except SceneFailure:
            # The scene stopped on its way. The window as it is then is what a reader needs.
            if stage.record():
                (directory / "geometry.txt").write_text(f"{stage.record()}\n")
            if stage.alive():
                stage.rest_pointer()
            raise
        (directory / "geometry.txt").write_text(f"{record}\n")
        check_geometry(scene, record, stage.remembered)

    try:
        stage.start()
        for check in (walk,
                      lambda: stage.capture(directory / "actual.png"),
                      lambda: check_log({**scene, "log_absent": [
                          *table["app"]["log_absent"], *scene.get("log_absent", [])]},
                          stage.log(), Path(__file__).parent)):
            try:
                check()
            except SceneFailure as failure:
                problems.append(str(failure))
        if problems:
            raise SceneFailure("; ".join(problems))
    finally:
        if stage.process and stage.alive():
            stage.process.send_signal(signal.SIGTERM)
            try:
                stage.process.wait(5)
            except subprocess.TimeoutExpired:
                stage.process.kill()


# --- The table and the commands -------------------------------------------------------------

def load_table(path):
    table = tomllib.loads(path.read_text())
    names = [scene["name"] for scene in table["scene"]]
    steps = {name[5:] for name in dir(Stage) if name.startswith("step_")}
    for scene in table["scene"]:
        if unknown := set(scene) - SCENE_KEYS:
            raise SystemExit(f"{scene['name']}: unknown {', '.join(sorted(unknown))}")
        if names.count(scene["name"]) > 1 or not re.fullmatch(r"[a-z0-9-]+", scene["name"]):
            raise SystemExit(f"{scene['name']}: a scene needs a name of its own, in lower-case")
        if scene["surface"] not in table["surface"]:
            raise SystemExit(f"{scene['name']}: no surface {scene['surface']}")
        if unknown := set(scene.get("fixtures", [])) - set(table["fixture"]):
            raise SystemExit(f"{scene['name']}: no fixture {', '.join(sorted(unknown))}")
        for step in scene.get("steps", []):
            if len(step) != 1 or not set(step) <= steps:
                raise SystemExit(f"{scene['name']}: unknown step {step}")
    return table


def baseline_of(table, scene):
    return ROOT / table["reference"]["baselines"] / f"{scene['name']}.png"


def same_toolkit(table, directory):
    marker = directory / "toolkit.txt"
    found = marker.read_text().strip() if marker.exists() else "unknown"
    return found.startswith(table["reference"]["version"]), found


def draw(table, arguments, scene, directory):
    """Start a display and a bus for one scene. Returns (exit status, what went wrong)."""
    shutil.rmtree(directory, ignore_errors=True)
    directory.mkdir(parents=True)
    # An application may show where a file is, so the scene sees its directory under a path
    # that does not depend on where the results go.
    with tempfile.TemporaryDirectory(prefix="scene-", dir=table["app"]["stage"]) as stage:
        seen = Path(stage) / "scene"
        seen.symlink_to(directory)
        return draw_at(table, arguments, scene, seen)


def draw_at(table, arguments, scene, directory):
    for name in scene.get("fixtures", []):
        for command in table["fixture"][name]["run"]:
            words = [word.replace("{scene}", str(directory)) for word in command]
            result = subprocess.run(words, cwd=ROOT, text=True, stdin=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            if result.returncode:
                return NOT_READY, f"its fixture {name} was not made: {result.stdout.strip()}"
    environment = {**os.environ, **table["app"].get("session_env", {})}
    command = [str(ROOT / "scripts/run-linux-isolated-xvfb-session.sh"),
               directory / "xvfb-evidence.txt", directory / "xvfb.log",
               f"-screen 0 {scene['screen']}x24 -nolisten tcp",
               str(ROOT / "scripts/run-linux-isolated-dbus-session.sh"),
               directory / "dbus-evidence.txt",
               sys.executable, "-B", __file__, "--table", arguments.table,
               "--play", scene["name"], arguments.binary, directory]
    result = subprocess.run([str(word) for word in command], env=environment, text=True,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT)
    (directory / "session.log").write_text(result.stdout)
    if result.returncode == 0:
        return 0, ""
    failure = directory / "failure.txt"
    reason = failure.read_text().strip() if failure.exists() else result.stdout.strip()[-600:]
    return result.returncode, reason


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def write_verdict(scene, directory, status, reason):
    """The proof --accept asks for: this screenshot, and that everything exact held for it.

    Written last. A run that was cut off leaves none, and nothing is read into its absence.
    """
    (directory / "verdict.json").write_text(json.dumps({
        "scene": scene["name"], "checks_passed": status == 0, "exit": status, "reason": reason,
        "screenshot_sha256": digest(directory / "actual.png")}, indent=2) + "\n")


def read_verdict(scene, directory):
    """What an earlier run said: None when its screenshot may be accepted, else why not."""
    try:
        verdict = json.loads((directory / "verdict.json").read_text())
    except (OSError, ValueError):
        return "no complete run of it is here: verdict.json is missing or unreadable"
    if not isinstance(verdict, dict) or verdict.get("scene") != scene["name"]:
        return "its verdict.json is not about this scene"
    if verdict.get("checks_passed") is not True or verdict.get("exit") != 0:
        return str(verdict.get("reason") or "its checks did not pass")
    if digest(directory / "actual.png") is None:
        return "there is no screenshot of it"
    if verdict.get("screenshot_sha256") != digest(directory / "actual.png"):
        return "actual.png is not the screenshot its checks passed for"
    return None


def judge(table, arguments, scene):
    """(verdict, text) of one scene: passed, updated, failed or not ready."""
    directory, problems = arguments.out / scene["name"], []
    if arguments.accept:
        refused = read_verdict(scene, directory)
    else:
        status, reason = draw(table, arguments, scene, directory)
        if status == NOT_READY:
            # Nothing is known about the scene yet. One scene again is cheaper than all of them.
            print(f"NOT READY {scene['name']}, once more: {reason}", flush=True)
            status, reason = draw(table, arguments, scene, directory)
        write_verdict(scene, directory, status, reason)
        if status == NOT_READY:
            return "not ready", reason
        refused = (reason or f"exit {status}") if status else None
    if refused:
        problems.append(refused)
    actual, diff = directory / "actual.png", directory / "diff.png"
    if arguments.geometry_only:
        return ("failed", refused) if refused else ("passed", "geometry only")
    # A scene whose claims failed is compared too: the image diff shows a reader what broke.
    if not actual.exists():
        return "failed", "; ".join(problems) or "it left no screenshot"
    try:
        look = None
        same, toolkit = same_toolkit(table, directory)
        if not same:
            problems.append(f"drawn by {toolkit}, but the baselines are of "
                            f"{table['reference']['version']}: compare it in "
                            f"{table['reference']['where']}, or use --geometry-only")
        else:
            look = compare_scene(scene, baseline_of(table, scene), actual, diff, table["compare"])
    except NotReady as failure:
        # One unreadable image is the problem of its scene, not of the rest.
        problems.append(f"its images could not be compared: {failure}")
    if look:
        if not refused and (arguments.update or arguments.accept):
            baseline_of(table, scene).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(actual, baseline_of(table, scene))
            return "updated", look + (f"; look at {diff}" if diff.exists() else "")
        problems.append(look + (f"; see {diff}" if diff.exists() else ""))
    return ("failed", "; ".join(problems)) if problems else ("passed", "")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--table", type=Path, required=True, help=argparse.SUPPRESS)
    parser.add_argument("--play", action="store_true", help=argparse.SUPPRESS)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--update", action="store_true",
                      help="draw the scenes and make what differs the new baseline")
    mode.add_argument("--accept", action="store_true",
                      help="like --update, from the screenshots that are in OUT_DIR already")
    mode.add_argument("--geometry-only", action="store_true",
                      help="check what is exact, on a machine whose toolkit draws differently")
    mode.add_argument("--list", action="store_true", help="name the scenes")
    parser.add_argument("words", nargs="*", metavar="BINARY OUT_DIR SCENE")
    arguments = parser.parse_args()
    table = load_table(arguments.table)
    words = arguments.words
    if arguments.play:
        name, binary, directory = words
        scene = next(scene for scene in table["scene"] if scene["name"] == name)
        directory = Path(directory)
        try:
            play_scene(table, scene, binary, directory)
        except SceneFailure as failure:
            (directory / "failure.txt").write_text(f"{failure}\n")
            return 1
        except NotReady as failure:
            (directory / "failure.txt").write_text(f"{failure}\n")
            return NOT_READY
        return 0
    if arguments.list:
        for scene in table["scene"]:
            print(f"{scene['name']:36} {scene['about']}")
        return 0

    app = table["app"]
    binary = words[0] if words else str(ROOT / app["binary"])
    arguments.binary = shutil.which(binary) or binary
    arguments.binary = os.path.abspath(arguments.binary)
    arguments.out = Path(words[1] if len(words) > 1 else ROOT / app["out"]).resolve()
    known = {scene["name"]: scene for scene in table["scene"]}
    if unknown := set(words[2:]) - set(known):
        parser.error(f"no scene {', '.join(sorted(unknown))}; --list names them")
    scenes = [known[name] for name in words[2:]] or table["scene"]
    # Finished screenshots are only compared: no display, window manager or player.
    needed = [*([] if arguments.accept else app["tools"]),
              *([] if shutil.which("magick") else ["convert", "compare", "identify"])]
    if missing := [tool for tool in needed if not shutil.which(tool)]:
        print(f"Missing required tool: {', '.join(missing)}", file=sys.stderr)
        return 127
    if not arguments.accept and not os.access(arguments.binary, os.X_OK):
        print(f"Missing executable: {arguments.binary}", file=sys.stderr)
        return 127

    # A baseline without a scene is compared with nothing and would only look like cover.
    baselines = ROOT / table["reference"]["baselines"]
    orphans = sorted(path.stem for path in baselines.glob("*.png") if path.stem not in known)
    verdicts = {}
    for scene in scenes:
        started = time.monotonic()
        verdict, text = judge(table, arguments, scene)
        verdicts.setdefault(verdict, []).append(scene["name"])
        print(f"{verdict.upper():9} {scene['name']} ({time.monotonic() - started:.0f}s)"
              + (f": {text}" if text else ""), flush=True)
    print("\n" + ", ".join(f"{len(names)} {verdict}" for verdict, names in verdicts.items()))
    if orphans:
        print(f"FAILED: no scene draws the baseline {', '.join(orphans)}; delete it")
    if failed := verdicts.get("failed"):
        print(f"FAILED scenes: {', '.join(failed)}")
        print("If the new look is meant, accept it: see scripts/scenes/README.md")
    if failed or orphans:
        return 1
    return NOT_READY if "not ready" in verdicts else 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Generate the Linux launcher icons from the OK Player About mark.

Usage: generate-linux-icons.py [--check]

Writes, under rust/packaging/linux:
  com.befeast.okplayer.svg                      hicolor scalable icon
  icons/hicolor/<N>x<N>/apps/com.befeast.okplayer.svg   fixed sizes 16..64
  com.befeast.okplayer.png                      256 px raster for the AppImage .DirIcon

The artwork matches the macOS app icon (the mark on a pale tile), but every
shape sits in one flat document: no nested <svg> element. QtSvg (and so
Quickshell and other Qt shells) renders a nested <svg> as nothing, which left
the launcher blank there. The mark is placed with one transform on one group.

--check regenerates into a scratch directory and fails when a checked-in file
differs, or when an SVG contains a nested <svg>. Rasterising needs rsvg-convert
(librsvg); --check compares the SVGs only, so it runs without librsvg.
"""
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parents[1]
BRAND = ROOT / "brand"
MARK = BRAND / "ok-player-mark.svg"
PACKAGING = ROOT / "rust" / "packaging" / "linux"
ICON_ID = "com.befeast.okplayer"
SVG_NS = "http://www.w3.org/2000/svg"
TILE = "M33 0H95C119 0 128 9 128 33V95C128 119 119 128 95 128H33C9 128 0 119 0 95V33C0 9 9 0 33 0Z"
# Where the mark sits on the 128-unit tile, as in the macOS icon (x, y, width, height).
MARK_BOX = (8, 20, 112, 88)
FIXED_SIZES = (16, 24, 32, 48, 64)
DIRICON_PIXELS = 256


def _fmt(value):
    text = f"{value:.6f}".rstrip("0").rstrip(".")
    return text or "0"


def mark_placement():
    """The single transform that fits the mark's viewBox into MARK_BOX, centred."""
    mark = ET.parse(MARK).getroot()
    _, _, width, height = (float(part) for part in mark.attrib["viewBox"].split())
    x, y, box_w, box_h = MARK_BOX
    scale = min(box_w / width, box_h / height)
    dx = x + (box_w - width * scale) / 2
    dy = y + (box_h - height * scale) / 2
    return f"translate({_fmt(dx)} {_fmt(dy)}) scale({_fmt(scale)})", list(mark)


def icon_svg(pixels):
    """The launcher icon as one flat SVG document `pixels` wide."""
    ET.register_namespace("", SVG_NS)
    tag = f"{{{SVG_NS}}}"
    light = json.loads((BRAND / "palette.json").read_text(encoding="utf-8"))["light"]
    canvas = ET.Element(f"{tag}svg", {
        "width": str(pixels), "height": str(pixels), "viewBox": "0 0 128 128",
    })
    ET.SubElement(canvas, f"{tag}path", {"d": TILE, "fill": light["canvas"]})
    # A subtle edge keeps the tile distinct against a light panel or wallpaper.
    ET.SubElement(canvas, f"{tag}path", {
        "d": TILE, "fill": "none", "stroke": light["borderSubtle"], "stroke-width": "2",
        "transform": "translate(1 1) scale(0.984375)",
    })
    transform, children = mark_placement()
    group = ET.SubElement(canvas, f"{tag}g", {"transform": transform})
    for child in children:
        group.append(child)
    ET.indent(canvas, space="  ")
    text = ET.tostring(canvas, encoding="unicode")
    if nested_svg(text):
        raise ValueError("generated icon contains a nested <svg>")
    return text + "\n"


def nested_svg(text):
    """Whether an SVG document has more than one <svg> element."""
    return len(re.findall(r"<(?:\w+:)?svg[\s>]", text)) != 1


def outputs():
    """{relative path: SVG text} for every checked-in vector icon."""
    files = {f"{ICON_ID}.svg": icon_svg(128)}
    for size in FIXED_SIZES:
        files[f"icons/hicolor/{size}x{size}/apps/{ICON_ID}.svg"] = icon_svg(size)
    return files


def rasterise(svg_text, pixels, output):
    with tempfile.TemporaryDirectory() as scratch:
        source = pathlib.Path(scratch, "icon.svg")
        source.write_text(svg_text, encoding="utf-8")
        subprocess.run(["rsvg-convert", "-w", str(pixels), "-h", str(pixels), "-f", "png",
                        "-o", str(output), str(source)], check=True)


def check():
    problems = []
    for relative, text in outputs().items():
        path = PACKAGING / relative
        current = path.read_text(encoding="utf-8") if path.is_file() else None
        if current != text:
            problems.append(f"{relative} differs from the generator output")
        elif nested_svg(current):
            problems.append(f"{relative} contains a nested <svg>")
    png = PACKAGING / f"{ICON_ID}.png"
    if not png.is_file() or not png.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"):
        problems.append(f"{png.name} is missing or not a PNG")
    for problem in problems:
        print(f"generate-linux-icons: {problem}", file=sys.stderr)
    return 1 if problems else 0


def main(argv):
    if argv[1:] == ["--check"]:
        return check()
    if argv[1:]:
        print(__doc__.strip().splitlines()[2], file=sys.stderr)
        return 2
    if not shutil.which("rsvg-convert"):
        print("generate-linux-icons: rsvg-convert (librsvg) is required", file=sys.stderr)
        return 1
    for relative, text in outputs().items():
        path = PACKAGING / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    rasterise(icon_svg(DIRICON_PIXELS), DIRICON_PIXELS, PACKAGING / f"{ICON_ID}.png")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

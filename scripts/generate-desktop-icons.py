#!/usr/bin/env python3
"""Generate Linux launcher SVGs and the multi-resolution Windows ICO.

Run with Python 3 and rsvg-convert. Use the same artwork as the macOS Welcome
tile, without the transparent padding reserved for the Finder and Dock.
"""
from pathlib import Path
import runpy
import struct
import tempfile

ROOT = Path(__file__).resolve().parents[1]
MAC = runpy.run_path(str(ROOT / "scripts/generate-macos-icon.py"))
LINUX = ROOT / "rust/packaging/linux"
WINDOWS = ROOT / "src/OkPlayer.App/Assets/OkPlayer.ico"


def tile(pixels):
    return "\n".join(line.rstrip() for line in MAC["icon_svg"](pixels, dock=False).splitlines())


def windows_icon(scratch):
    sizes = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
    directory = bytearray(struct.pack("<HHH", 0, 1, len(sizes)))
    pixels = bytearray()
    offset = 6 + 16 * len(sizes)
    for size in sizes:
        png = MAC["rasterise"](tile(size), size, scratch)
        # ICO encodes a 256-pixel edge as zero.
        edge = size % 256
        directory.extend(struct.pack("<BBBBHHII", edge, edge, 0, 0, 1, 32,
                                     len(png), offset + len(pixels)))
        pixels.extend(png)
    return directory + pixels


def main():
    name = "com.befeast.okplayer.svg"
    (LINUX / name).write_text(tile(128) + "\n", encoding="utf-8")
    for size in (16, 24, 32, 48, 64):
        path = LINUX / "icons/hicolor" / f"{size}x{size}/apps" / name
        path.write_text(tile(size) + "\n", encoding="utf-8")
    with tempfile.TemporaryDirectory() as scratch:
        WINDOWS.write_bytes(windows_icon(scratch))


if __name__ == "__main__":
    main()

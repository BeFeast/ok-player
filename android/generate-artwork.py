#!/usr/bin/env python3
"""Recreate the launcher banner, icon and header mark from OK Player's original mark.

Needs rsvg-convert and DejaVu Sans. Normal builds use the checked-in pictures.
"""
import json
from pathlib import Path
import subprocess

HERE = Path(__file__).resolve().parent
BRAND = HERE.parent / "brand"
RES = HERE / "app/src/main/res"
LIGHT = json.loads((BRAND / "palette.json").read_text())["light"]
MARK = (BRAND / "ok-player-mark.svg").read_text().split("?>")[-1]


def mark(x, y, width):
    return MARK.replace("<svg ", f'<svg x="{x}" y="{y}" width="{width}" height="{width * 96 / 124}" ', 1)


def render(name, width, height, body):
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">{body}</svg>'
    file = RES / name
    file.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["rsvg-convert", "-o", str(file)], input=svg.encode(), check=True)


# 320x180 dp is the size Android TV asks for.
render("drawable-xhdpi/banner.png", 640, 360, f'''<rect width="640" height="360" fill="{LIGHT['canvas']}"/>
    {mark(40, 108, 186)}<text x="250" y="202" font-family="DejaVu Sans" font-size="60" font-weight="bold"
    fill="{LIGHT['text']}">OK Player</text>''')
render("mipmap-xxxhdpi/ic_launcher.png", 192, 192,
       f'<rect width="192" height="192" rx="34" fill="{LIGHT["surface"]}"/>{mark(20, 37, 152)}')
render("drawable-xhdpi/mark.png", 120, 72,
       f'<rect width="120" height="72" rx="12" fill="{LIGHT["surface"]}"/>{mark(19, 4, 82)}')

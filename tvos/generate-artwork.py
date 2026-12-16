#!/usr/bin/env python3
"""Recreate tvOS parallax icons and Top Shelf art from OK Player's original mark.

Run with Python and rsvg-convert. Normal app builds use the checked-in catalogue.
"""
import json
import subprocess
import xml.etree.ElementTree as ET
from pathlib import Path

HERE = Path(__file__).resolve().parent
BRAND = HERE.parent / "brand"
ASSETS = HERE / "App/Assets.xcassets"
ICONS = ASSETS / "Player.brandassets"
NS = "http://www.w3.org/2000/svg"
ET.register_namespace("", NS)
PALETTE = json.loads((BRAND / "palette.json").read_text())["light"]


def metadata(folder, **values):
    folder.mkdir(exist_ok=True, parents=True)
    values["info"] = dict(author="xcode", version=1)
    (folder / "Contents.json").write_text(json.dumps(values, indent=2) + "\n")


def artwork(name, width, height):
    mark = ET.parse(BRAND / "ok-player-mark.svg").getroot()
    for node in list(mark):
        shape = node.tag.rsplit("}", 1)[-1]
        if (name == "Play" and shape == "g") or (name == "Ticks" and shape == "path"):
            mark.remove(node)
    mark.attrib.update(width="310", height="240")
    svg = ET.tostring(mark, encoding="unicode")
    if name == "Background":
        return f'''<defs><linearGradient id="paper" x2="0" y2="1">
            <stop stop-color="{PALETTE['surface']}"/>
            <stop offset="1" stop-color="{PALETTE['selected']}"/>
            </linearGradient></defs>
            <rect width="400" height="240" fill="url(#paper)"/>'''
    if name == "Shelf":
        return f'''<rect width="{width}" height="{height}" fill="{PALETTE['canvas']}"/>
            <g transform="translate({width/2-520},192) scale(1.4)">{svg}</g>
            <text x="{width/2-55}" y="405" font-family="DejaVu Sans" font-size="110"
                fill="{PALETTE['text']}" font-weight="bold">OK Player</text>'''
    return f'<g transform="translate(45,0)">{svg}</g>'


def render(folder, name, width, height, store=False):
    images = []
    folder.mkdir(parents=True, exist_ok=True)
    for scale in ([1] if store else [1, 2]):
        filename = name + ("" if scale == 1 else "@2x") + ".png"
        image = dict(filename=filename, idiom="tv")
        if not store:
            image["scale"] = f"{scale}x"
        images.append(image)
        body = artwork(name, width, height)
        svg = f'<svg xmlns="{NS}" width="{width}" height="{height}">{body}</svg>'
        subprocess.run(["rsvg-convert", "-w", str(1280 if store else width * scale),
                        "-h", str(768 if store else height * scale), "-o", str(folder / filename)],
                       input=svg.encode(), check=True)
    metadata(folder, images=images)


def main():
    metadata(ASSETS)
    assets = []
    for name, width, height in [("Store", 1280, 768), ("App", 400, 240)]:
        stack = ICONS / f"{name}.imagestack"
        layers = []
        for part in ("Play", "Ticks", "Background"):
            layer = stack / f"{part}.imagestacklayer"
            metadata(layer)
            layers.append(dict(filename=layer.name))
            render(layer / "Content.imageset", part, 400, 240, store=name == "Store")
        metadata(stack, layers=layers)
        assets.append(dict(filename=stack.name, idiom="tv", role="primary-app-icon",
                           size=f"{width}x{height}"))
    for width, suffix in ((1920, ""), (2320, "-wide")):
        shelf = ICONS / f"Shelf{suffix}.imageset"
        render(shelf, "Shelf", width, 720)
        assets.append(dict(filename=shelf.name, idiom="tv", role=f"top-shelf-image{suffix}",
                           size=f"{width}x720"))
    metadata(ICONS, assets=assets)
    render(ASSETS / "PlayerMark.imageset", "Mark", 400, 240)


if __name__ == "__main__":
    main()

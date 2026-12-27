#!/usr/bin/env python3
"""Write an icon theme and select it for one scene's private desktop (#731).

    make-icon-theme.py hostile|stripped SCENE_DIRECTORY

`hostile` carries every name in standard-icon-names.txt, each drawn as a marker nobody could
take for an icon of the player. `stripped` carries nothing, like a machine with no theme.
"""
from pathlib import Path
import sys

MARKER = ('<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24">'
          '<rect x="2" y="2" width="20" height="20" fill="#f2f2f2"/>'
          '<rect x="7" y="7" width="10" height="10" fill="#101010"/></svg>')


def main():
    kind, scene = sys.argv[1], Path(sys.argv[2])
    name = {"hostile": "OkpHostileTheme", "stripped": "OkpStrippedTheme"}[kind]
    theme = scene / "data/icons" / name
    folders = ["status/24", "actions/24"]
    index = [f"[Icon Theme]\nName={name}\nComment=Scene fixture\n"
             + ("Inherits=hicolor\n" if kind == "hostile" else "")
             + f"Directories={','.join(folders)}\n"]
    for folder in folders:
        (theme / folder).mkdir(parents=True)
        index.append(f"[{folder}]\nSize=24\nType=Fixed\nContext={folder.split('/')[0].title()}\n")
        if kind == "hostile":
            for icon in (Path(__file__).parent / "standard-icon-names.txt").read_text().split():
                (theme / folder / f"{icon}.svg").write_text(MARKER)
    (theme / "index.theme").write_text("\n".join(index))
    # The way KDE hands GTK its icon theme, which is the desktop of the report.
    for version in ("gtk-3.0", "gtk-4.0"):
        settings = scene / "config" / version / "settings.ini"
        settings.parent.mkdir(parents=True)
        settings.write_text(f"[Settings]\ngtk-icon-theme-name={name}\n")
    # With this as the only system data directory no installed icon is left to inherit. The
    # MIME database stays: without it GTK cannot tell that a file is an SVG, ours included.
    (scene / "no-icons").mkdir()
    (scene / "no-icons/mime").symlink_to("/usr/share/mime")
    # The Integration page says which of these programs the machine has, and asks them.
    (scene / "bin").mkdir()
    for tool in ("xdg-mime", "update-desktop-database"):
        (scene / "bin" / tool).write_text("#!/bin/sh\nexit 0\n")
        (scene / "bin" / tool).chmod(0o755)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Check that a macOS ZIP can update itself in the app.

Usage: check-macos-update-bundle.py ZIP SIGNING_TXT [--require-self-signed]

The app decides between in-app updates and "manual updates" from two facts in
its own bundle: Info.plist `OKPUpdateSigningMode` is `self-signed`, and
`Contents/MacOS/okp-updater` is an executable file. This check reads both from
the ZIP and compares the stamped mode with the signature the build actually
applied (`mode=` in the build's signing.txt), so a bundle signed with the
persistent identity can no longer ship stamped `ad-hoc` and fall back to manual
updates. With --require-self-signed an ad-hoc build is refused as well; the
publisher uses that.
"""
import argparse
import plistlib
import sys
import zipfile

APP = "OK Player.app/Contents"
HELPER = f"{APP}/MacOS/okp-updater"
PLAYER = f"{APP}/MacOS/ok-player"
MODES = ("self-signed", "ad-hoc")


def signing_mode(lines):
    """The mode the build signed with, from the `mode=...` line of signing.txt."""
    for line in lines:
        if line.startswith("mode="):
            mode = (line[len("mode="):].split() or [""])[0]
            if mode in MODES:
                return mode
            break
    raise ValueError("signing.txt does not name the signing mode")


def executable(info):
    mode = info.external_attr >> 16
    return info.create_system == 3 and mode & 0o170000 == 0o100000 and mode & 0o111 == 0o111


def problems(archive, signed, require_self_signed=False):
    """Every reason the ZIP would not get in-app updates; empty when it would."""
    found = []
    with zipfile.ZipFile(archive) as bundle:
        names = {info.filename: info for info in bundle.infolist()}
        try:
            plist = plistlib.loads(bundle.read(f"{APP}/Info.plist"))
        except (KeyError, plistlib.InvalidFileException):
            return ["the ZIP has no readable Info.plist"]
    stamped = plist.get("OKPUpdateSigningMode")
    if plist.get("OKPPackageKind") != "ZIP preview":
        found.append("Info.plist does not mark the bundle as a ZIP package")
    if stamped != signed:
        found.append(f"Info.plist says OKPUpdateSigningMode={stamped!r}, but the app was signed {signed}")
    if require_self_signed and signed != "self-signed":
        found.append("the app is not signed with the persistent identity")
    for path, name in ((HELPER, "okp-updater"), (PLAYER, "ok-player")):
        if path not in names:
            found.append(f"the bundle has no {name}")
        elif not executable(names[path]):
            found.append(f"{name} is not an executable file in the ZIP")
    return found


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("zip")
    parser.add_argument("signing")
    parser.add_argument("--require-self-signed", action="store_true")
    args = parser.parse_args(argv[1:])
    try:
        with open(args.signing) as handle:
            signed = signing_mode(handle.read().splitlines())
        found = problems(args.zip, signed, args.require_self_signed)
    except (OSError, ValueError, zipfile.BadZipFile) as error:
        print(f"check-macos-update-bundle: {error}", file=sys.stderr)
        return 1
    for problem in found:
        print(f"check-macos-update-bundle: {problem}", file=sys.stderr)
    print(f"signing_mode={signed} in_app_updates={'yes' if signed == 'self-signed' and not found else 'no'}")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

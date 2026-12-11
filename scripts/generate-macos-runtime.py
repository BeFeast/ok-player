#!/usr/bin/env python3
"""Assemble the pinned libmpv runtime prefix the macOS build links and bundles.

Usage: generate-macos-runtime.py --inputs DIR --prefix DIR

The one place the macOS runtime is pinned. .github/workflows/macos-player-preview.yml
and scripts/macos-local-release.py both call it, so a hosted build and a local signed
release cannot bundle different dylibs.

Every input comes from a public source and is pinned by SHA-256: the upstream
media-kit/libmpv-darwin-build v0.7.2 dylibs and the mpv 0.36.0 headers, assembled into
the prefix layout scripts/build-macos-preview.sh expects (lib/*.dylib, include/mpv/*.h,
provenance.json). provenance.json is regenerated from the dylibs themselves and must
hash to PROVENANCE_SHA256, the hash of the provenance.json inside the Forgejo runtime
package. It records the SHA-256 and load commands of every dylib, so a match proves the
dylibs are byte-identical to the ones the Forgejo build bundles.

Downloads go through curl, as the workflow always did; Python's own TLS stack on a Mac
depends on which Python it is. Runs with Python 3.9, the version Xcode ships.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import sys

RUNTIME_URL = ("https://github.com/media-kit/libmpv-darwin-build/releases/download/v0.7.2/"
               "libmpv-libs_v0.7.2_macos-arm64-video-full.tar.gz")
RUNTIME_SHA256 = "9dfda56bd9ec860b8f66c9b73bba16a61cec9bcf3ffc5ad9630e180123bf0a4f"
RUNTIME_MEMBER = "libmpv-libs_v0.7.2_macos-arm64-video-full"
HEADERS_URL = "https://github.com/mpv-player/mpv/archive/refs/tags/v0.36.0.tar.gz"
HEADERS_SHA256 = "29abc44f8ebee013bb2f9fe14d80b30db19b534c679056e4851ceadf5a5e8bf6"
HEADERS_MEMBER = "mpv-0.36.0/libmpv"
HEADERS = ("client", "render", "render_gl", "stream_cb")
PROVENANCE_SHA256 = "6889455464efd32cbe1fc75b6deb0a9a3719f7138dc1cdb82c925aaed1bd166b"


class PinError(Exception):
    """A pinned input or the assembled prefix is not the one pinned here."""


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def require_sha256(path, expected):
    actual = sha256_file(path)
    if actual != expected:
        raise PinError(f"{Path(path).name}: SHA-256 {actual}, pinned {expected}")


def load_commands(path):
    """LC_ID_DYLIB, LC_LOAD_DYLIB and LC_RPATH, in load-command order."""
    data = Path(path).read_bytes()
    magic, _, _, _, ncmds, _, _, _ = struct.unpack_from("<8I", data, 0)
    if magic != 0xFEEDFACF:
        raise PinError(f"{Path(path).name} is not a 64-bit Mach-O file")
    offset, result = 32, []
    for _ in range(ncmds):
        cmd, size = struct.unpack_from("<2I", data, offset)
        if cmd in (0xC, 0xD, 0x8000001C):
            start = offset + struct.unpack_from("<I", data, offset + 8)[0]
            value = data[start:data.index(b"\0", start)].decode()
            result.append({"command": hex(cmd), "value": value})
        offset += size
    return result


def provenance(prefix):
    """The provenance.json bytes for the dylibs under PREFIX/lib."""
    libraries = [
        {
            "name": lib.name,
            "sha256": sha256_file(lib),
            "load_commands": load_commands(lib),
        }
        for lib in sorted((Path(prefix) / "lib").glob("*.dylib")) if not lib.name.startswith(".")
    ]
    document = {
        "runtime": "media-kit/libmpv-darwin-build v0.7.2 macos-arm64-video-full",
        "mpv_version": "0.36.0",
        "upstream_url": RUNTIME_URL,
        "upstream_sha256": RUNTIME_SHA256,
        "matching_header_source": HEADERS_URL,
        "matching_header_archive_sha256": HEADERS_SHA256,
        "header_version_provenance": "https://github.com/media-kit/libmpv-darwin-build/blob/v0.7.2/packages.lock.nix",
        "architecture": "arm64",
        "libraries": libraries,
        "native_execution": "pending",
    }
    return (json.dumps(document, indent=2) + "\n").encode()


def is_complete(prefix):
    """True when PREFIX already holds the pinned runtime: provenance matches the dylibs."""
    prefix = Path(prefix)
    stored = prefix / "provenance.json"
    if not stored.is_file() or sha256_file(stored) != PROVENANCE_SHA256:
        return False
    if not all((prefix / "include/mpv" / f"{name}.h").is_file() for name in HEADERS):
        return False
    return hashlib.sha256(provenance(prefix)).hexdigest() == PROVENANCE_SHA256


def download(url, destination, expected):
    if not (Path(destination).is_file() and sha256_file(destination) == expected):
        subprocess.run(["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
                        url, "-o", str(destination)], check=True)
    require_sha256(destination, expected)


def assemble(inputs, prefix):
    inputs, prefix = Path(inputs), Path(prefix)
    inputs.mkdir(parents=True, exist_ok=True)
    libs_archive, headers_archive = inputs / "libs.tar.gz", inputs / "mpv.tar.gz"
    download(RUNTIME_URL, libs_archive, RUNTIME_SHA256)
    download(HEADERS_URL, headers_archive, HEADERS_SHA256)
    for directory in (inputs / "libs", inputs / "mpv", prefix):
        if directory.exists():
            shutil.rmtree(directory)
    for directory in (inputs / "libs", inputs / "mpv", prefix / "lib", prefix / "include/mpv"):
        directory.mkdir(parents=True)
    subprocess.run(["tar", "-xzf", str(libs_archive), "-C", str(inputs / "libs")], check=True)
    dylibs = sorted(path for path in (inputs / "libs" / RUNTIME_MEMBER).glob("*.dylib")
                    if not path.name.startswith("."))
    if not dylibs:
        raise PinError(f"{RUNTIME_MEMBER} holds no dylibs")
    for dylib in dylibs:
        shutil.copy(dylib, prefix / "lib" / dylib.name)
    subprocess.run(["tar", "-xzf", str(headers_archive), "-C", str(inputs / "mpv"), HEADERS_MEMBER],
                   check=True)
    for name in HEADERS:
        shutil.copy(inputs / "mpv" / HEADERS_MEMBER / f"{name}.h", prefix / "include/mpv")
    data = provenance(prefix)
    (prefix / "provenance.json").write_bytes(data)
    # Same provenance bytes as the Forgejo runtime package: same dylib set and contents.
    actual = hashlib.sha256(data).hexdigest()
    if actual != PROVENANCE_SHA256:
        raise PinError(f"provenance.json: SHA-256 {actual}, pinned {PROVENANCE_SHA256}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--inputs", type=Path, required=True, help="download and extraction directory")
    parser.add_argument("--prefix", type=Path, required=True, help="runtime prefix to (re)create")
    args = parser.parse_args(argv)
    try:
        assemble(args.inputs, args.prefix)
    except (OSError, PinError, subprocess.CalledProcessError, struct.error) as error:
        print(f"generate-macos-runtime: {error}", file=sys.stderr)
        return 1
    print(f"Pinned libmpv runtime assembled at {args.prefix}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

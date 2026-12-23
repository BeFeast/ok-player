#!/usr/bin/env python3
"""Publish a verified macOS ZIP using OK Player's existing R2 authority."""
import argparse
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile
import zipfile

PREFIX = "ok-player/macos"
FILENAME = "ok-player-macos-arm64.zip"
BUNDLE_ID = "uk.oklabs.ok-player"
KEYCHAIN = "OK Player.app/Contents/Helpers/okp-jellyfin-keychain"
KEYCHAIN_SHA256 = "05898083c2426cf969b90c9d0aee2d165fb9bd733802d284fb29b531f7c21455"
SIGNING_CERTIFICATE = "C559D043379C4CB20AB2A1432B593E89AA7706A6"


def appimage_publisher():
    source = Path(__file__).with_name("linux-appimage.py")
    spec = importlib.util.spec_from_file_location("ok_player_release", source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def update_bundle():
    source = Path(__file__).with_name("check-macos-update-bundle.py")
    spec = importlib.util.spec_from_file_location("check_macos_update_bundle", source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def build_order(build):
    if not re.fullmatch(r"[1-9][0-9]*\.(?:0|[1-9][0-9]*)", build):
        raise ValueError("The ZIP has an invalid build number")
    first, second = build.split(".")
    return int(first), int(second)


def describe(directory, source):
    if not re.fullmatch(r"[0-9a-f]{40}", source):
        raise ValueError("Expected the exact Forgejo source SHA")
    if (directory / "source-sha.txt").read_text().strip() != source:
        raise ValueError("The build receipt names a different source")
    signing = (directory / "signing.txt").read_text().splitlines()
    expected_requirement = f'identifier "{BUNDLE_ID}" and certificate leaf = H"{SIGNING_CERTIFICATE.lower()}"'
    if (f"mode=self-signed identity={SIGNING_CERTIFICATE}" not in signing
            or f"designated_requirement={expected_requirement}" not in signing):
        raise ValueError("The update ZIP requires OK Player's persistent macOS signing identity")
    archive = directory / FILENAME
    if not 1024 <= archive.stat().st_size <= 512 * 1024 * 1024:
        raise ValueError("The ZIP is outside the supported update size")
    image = archive.read_bytes()
    sha256 = hashlib.sha256(image).hexdigest()
    if (directory / "SHA256SUMS.txt").read_text().split() != [sha256, FILENAME]:
        raise ValueError("The ZIP differs from the build receipt's checksum")
    check = update_bundle()
    if check.problems(io.BytesIO(image), check.signing_mode(signing), require_self_signed=True):
        raise ValueError("The ZIP does not contain the expected update-capable bundle")
    # Inspect the same bytes that will be signed. The digest includes the
    # original client's embedded signature, verified at Mac packaging time.
    with zipfile.ZipFile(io.BytesIO(image)) as bundle:
        helpers = [entry for entry in bundle.infolist() if entry.filename.casefold() == KEYCHAIN.casefold()]
        if (len(helpers) != 1 or helpers[0].filename != KEYCHAIN or helpers[0].create_system != 3
                or helpers[0].external_attr >> 16 != 0o100755 or helpers[0].file_size > 1024 * 1024
                or hashlib.sha256(bundle.read(helpers[0])).hexdigest() != KEYCHAIN_SHA256):
            raise ValueError("The ZIP requires the original signed Jellyfin Keychain helper")
        info = plistlib.loads(bundle.read("OK Player.app/Contents/Info.plist"))
        if info["CFBundleIdentifier"] != BUNDLE_ID or info["OKPSourceSHA"] != source:
            raise ValueError("The ZIP does not contain the expected update-capable bundle")
    build, version = info["CFBundleVersion"], info["CFBundleShortVersionString"]
    build_order(build)
    if "OKPTestBase" in info:
        raise ValueError("A test build cannot be published")
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version):
        raise ValueError("The ZIP has an invalid version number")
    return image, {"source": source, "build": build, "version": version, "filename": FILENAME,
                   "sha256": sha256, "size": len(image)}


def require_main_source(repo, source):
    git = ["git", "--no-replace-objects", "-C", str(repo)]
    if subprocess.check_output(git + ["rev-parse", "--is-shallow-repository"], text=True).strip() != "false":
        raise ValueError("The publisher requires full Forgejo history")
    history = subprocess.check_output(git + ["rev-list", "--first-parent", "refs/remotes/origin/main"], text=True)
    if source not in history.splitlines():
        raise ValueError("The Beta source must be a first-parent revision of origin/main")


def publish(directory, source):
    require_main_source(Path(__file__).resolve().parents[1], source)
    common = appimage_publisher()
    image, metadata = describe(directory, source)
    provenance = common.encode(metadata)
    archive = f"{PREFIX}/builds/{metadata['build']}"
    key = f"{archive}/{FILENAME}"
    release = {**metadata, "schema": 1, "platform": "macos-arm64", "channel": "beta",
               "fingerprint": common.FINGERPRINT, "key": key, "provenance_sha256": common.digest(provenance)}

    with tempfile.TemporaryDirectory(prefix="okp-macos-beta-") as work:
        verification = Path(work) / "verify"
        signing = Path(work) / "signing"
        for home in (verification, signing):
            home.mkdir(mode=0o700)
        keyring = Path(__file__).resolve().parents[1] / "rust/packaging/linux/ok-player-archive-keyring.asc"
        verifier = common.Verifier(verification, keyring)
        try:
            subprocess.run(["gpg", "--homedir", signing, "--batch", "--import"], check=True,
                           input=os.environ["OKP_GPG_PRIVATE_KEY"].encode(), capture_output=True)
            store = common.Store()

            def signer(data):
                return common.sign(data, signing, verifier)

            common.publish_signed_archive(store, archive, metadata["filename"], image, provenance,
                                          common.encode(release), signer, verifier)
            common.publish_channel(store, release, signer, verifier, prefix=PREFIX,
                                   order=build_order)
        finally:
            if shutil.which("gpgconf"):
                subprocess.run(["gpgconf", "--homedir", signing, "--kill", "all"], check=False)

    print(f"{common.ORIGIN}/{key} SHA-256 {metadata['sha256']}")
    print(f"Version {metadata['version']} · Build {metadata['build']} · Source {source}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifact", type=Path, required=True)
    parser.add_argument("--source", required=True)
    args = parser.parse_args()
    try:
        publish(args.artifact, args.source)
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        raise SystemExit(f"macOS beta publication failed: {error}") from None

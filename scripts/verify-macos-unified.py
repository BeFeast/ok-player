#!/usr/bin/env python3
"""Run the isolated macOS preview with fresh profiles and synthetic media."""

import argparse
import datetime
import errno
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PREVIEW = "uk.oklabs.ok-player.unified-preview"
JELLYFIN_MODES = {"jellyfin-history": "history", "unified-copies": "copies", "unified-series": "series",
                  "unified-libraries": "libraries"}
SCENARIOS = ("unified-history", "unified-shelf", "unified-folders", "unified-queue", "unified-finder",
             *JELLYFIN_MODES, "unified-jellyfin-tools", "open-direct-url", "open-youtube")

# These isolated subsets never paste into, clear or read the system clipboard.
# The existing verifier asserts decoded frames and the original watch identity.
WEB_STEPS = {
    "open-direct-url": ("open_url_open_sheet", "open_url_submit_direct", "open_url_invalid_preserves"),
    "open-youtube": ("youtube_missing_tooling", "youtube_resolve_and_play", "youtube_private_and_stale"),
}


def preflight(bundle):
    app = bundle.resolve(strict=True)
    if app.suffix != ".app" or "Applications" in app.parts:
        raise ValueError("Choose the separate, uninstalled preview")
    with (app / "Contents/Info.plist").open("rb") as file:
        info = plistlib.load(file)
    executable = (app / "Contents/MacOS" / info["CFBundleExecutable"]).resolve(strict=True)
    if (info["CFBundleIdentifier"] != PREVIEW or executable.parent != app / "Contents/MacOS"
            or info.get("CFBundleDocumentTypes") or info.get("CFBundleURLTypes")
            or (executable.parent / "okp-updater").exists()):
        raise ValueError("Unexpected app identity, handler, executable or updater")
    subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], check=True)
    return executable, info.get("OKPSourceSHA")


def seed_shelf(profile, movie):
    # Keep each episode and all twelve inspections on one local day even
    # when the test is run just after midnight.
    noon = datetime.datetime.now().replace(hour=12, minute=0, second=0, microsecond=0)
    when = int((noon - datetime.timedelta(days=1)).timestamp())
    media = profile / "samples"
    media.mkdir()
    first = media / "Harbour (2024).mov"
    try:
        os.link(movie, first)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise
        shutil.copyfile(movie, first)
    files = {}
    movies = [first.name, "Hills (2022).mov", "Birds (2023).mov", "Sky (2019).mov"]
    episodes = [f"Signal.S01E0{i}.mov" for i in range(4, 0, -1)]
    for index, name in enumerate(movies + episodes + [f"Clip {i}.mov" for i in range(12)]):
        path = media / name
        if path != first:
            os.link(first, path)
        finished = 5 <= index < 8
        mark = {"position": 0 if finished else (4 if index >= 8 else 360 - index * 20), "duration": 734,
                "updated_at_unix": when - index * 10, "finished": finished, "view": {"device": "Mac"}}
        if index == 0:
            mark["preview_from"] = 68
        files[str(path)] = mark
    (profile / "data").mkdir()
    (profile / "data/history.json").write_text(json.dumps({"version": 2, "files": files}))


def verify_web(command, scenario, synthetic, profile, out, env, log):
    spec = importlib.util.spec_from_file_location("macos_local", ROOT / "scripts/verify-macos-local.py")
    local = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(local)
    name = profile.parent / (scenario + ".json")
    document = {"schema_version": 1, "id": scenario, "fixture": synthetic.name,
                "appearances": ["light", "dark"], "steps": [{"action": action} for action in WEB_STEPS[scenario]]}
    name.write_text(json.dumps(document))
    command[1] = f"--verify-scenario={name}"
    youtube = scenario == "open-youtube"
    with local.open_url_fixture(synthetic, profile.parent, youtube) as (base, resolver):
        command.append(f"--verify-http-fixture={base}")
        if resolver:
            command.append(f"--verify-yt-dlp={resolver}")
        code = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT, env=env, timeout=100, check=False).returncode
    paths = json.loads((profile.parent / "open-url-loopback.json").read_text())
    (out / "loopback.json").write_text(json.dumps({"steps": WEB_STEPS[scenario], "requests": paths}, indent=2))
    if "direct.mp4" not in paths or "yt-stale.mp4" in paths or (youtube and "yt-muxed.mp4" not in paths):
        print("Unexpected loopback request sequence", paths, file=log)
        return 2
    return code


def verify(app, executable, movie, synthetic, scenario, appearance, out, env):
    out.mkdir()
    scripts = ROOT / "scripts"
    with tempfile.TemporaryDirectory(prefix="okp-unified-") as temp:
        profile = Path(temp).resolve(strict=True) / "profile"
        profile.mkdir(mode=0o700)
        if any(profile.iterdir()) or profile.is_symlink() or profile.stat().st_mode & 0o077:
            raise ValueError("Not a new private verification profile")
        config = profile / "config"
        config.mkdir()
        (config / "settings.json").write_text(json.dumps({"version": 2, "playback": {"volume": 0.0}}))
        if scenario == "unified-shelf":
            seed_shelf(profile, movie)
        fixture = synthetic if scenario == "unified-jellyfin-tools" or scenario in WEB_STEPS else movie
        command = [str(executable), f"--verify-scenario={ROOT / 'macos/verification' / (scenario + '.json')}",
                   f"--verify-fixture={fixture}", f"--verify-output={out}", f"--verify-profile={profile}",
                   f"--verify-appearance={appearance}"]
        if scenario in JELLYFIN_MODES:
            command = [sys.executable, "-B", str(scripts / "verify-jellyfin-history.py"), "--app", str(app),
                       "--fixture", str(synthetic), "--output", str(out), "--appearance", appearance,
                       "--mode", JELLYFIN_MODES[scenario]]
        if scenario == "unified-jellyfin-tools":
            command = [sys.executable, "-B", str(scripts / "verify-jellyfin-hover.py"), str(synthetic), "--", *command]
        with out.with_suffix(".log").open("x") as log:
            if scenario in WEB_STEPS:
                code = verify_web(command, scenario, synthetic, profile, out, env, log)
            else:
                code = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT, env=env, check=False).returncode
        report = out / "app-result.json"
        result = json.loads(report.read_text()) if report.is_file() else {}
        passed = code == 0 and result.get("status") == "passed" and not result.get("assertion_failures")
        return {"passed": passed, "exit": code, "error": result.get("error"), "sha": result.get("source_sha")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("app", "movie", "synthetic", "output"):
        parser.add_argument("--" + arg, type=Path, required=True)
    parser.add_argument("--appearance", choices=["light", "dark", "both"], default="both")
    parser.add_argument("--scenario", action="append", choices=SCENARIOS)
    args = parser.parse_args()
    app = args.app.resolve(strict=True)
    executable, sha = preflight(app)
    if not isinstance(sha, str) or len(sha) != 40 or any(char not in "0123456789abcdef" for char in sha):
        parser.error("The preview must identify its full source commit")
    movie = args.movie.resolve(strict=True)
    synthetic = args.synthetic.resolve(strict=True)
    if not movie.is_file() or synthetic.name != "Midnight.mp4" or not synthetic.is_file():
        parser.error("Provide a long test movie and the synthetic Midnight.mp4")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    if any(out.iterdir()):
        parser.error("The output directory must be empty")
    env = {k: v for k, v in os.environ.items() if not k.startswith("OKP_")}
    report = {"preview": PREVIEW, "sha": sha, "executable_sha256": hashlib.sha256(executable.read_bytes()).hexdigest(),
              "checks": {}}
    for theme in (("light", "dark") if args.appearance == "both" else (args.appearance,)):
        for scenario in args.scenario or SCENARIOS:
            key = f"{theme}-{scenario}"
            result = verify(app, executable, movie, synthetic, scenario, theme, out / key, env)
            report["checks"][key] = result
            print(key, result, flush=True)
            (out / "result.json").write_text(json.dumps(report, indent=2) + "\n")
    return int(any(not check["passed"] or check["sha"] != sha for check in report["checks"].values()))


if __name__ == "__main__":
    sys.exit(main())

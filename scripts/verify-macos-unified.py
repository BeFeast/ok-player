#!/usr/bin/env python3
"""Isolated synthetic scenarios for the separate preview and the hosted ZIP verifier."""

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
# The step in each of these specs dispatches a complete native verification.
# Its interaction record identifies the case even when it takes no screenshot.
HOSTED = {
    "unified-history": "close-private-reopen-eof",
    "unified-shelf": "shelf-groups",
    "unified-folders": "folder-scope",
    "unified-queue": "play-next",
    "unified-finder": "native-open-event",
    "jellyfin-history": "verified-jellyfin-viewing",
    "unified-copies": "verified-local-copy",
    "unified-series": "explicit-next-episode",
    "unified-libraries": "library-access",
    "unified-jellyfin-tools": "jellyfin-quick-connect",
}


def fixture_name(name):
    return "Midnight.mp4" if name in JELLYFIN_MODES or name == "unified-jellyfin-tools" else "movie.mov"


def generate_movie(command, ffmpeg, path):
    # The legacy shelf records a 734s movie. Jellyfin needs distinct chapter
    # frames and a short clip for the validated range copies and Trickplay.
    short = path.name == "Midnight.mp4"
    seconds = 30 if short else 734
    video = "testsrc2=size=640x360:rate=24" if short else "testsrc=size=320x180:rate=12"
    command(ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", video, "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
            "-t", str(seconds), "-c:v", "libx264", "-preset", "veryfast", "-threads", "2",
            "-pix_fmt", "yuv420p", "-g", "12", "-c:a", "aac", "-movflags", "+faststart", path, timeout=120)
    return seconds


def run_hosted(executable, scenario, movie, temporary, out, appearance, ffmpeg, source_sha):
    """Run only the already relocated, codesign-checked ZIP from verify-macos-local."""
    name = scenario.stem
    root = temporary.resolve(strict=True) / appearance
    root.mkdir(mode=0o700)
    profile, home, tools = root / "profile", root / "home", root / "tools"
    media, evidence = root / "media", root / "evidence"
    for directory in (profile, home, tools, media, evidence):
        directory.mkdir(mode=0o700)
    ffmpeg = ffmpeg.resolve(strict=True)
    (tools / "ffmpeg").symlink_to(ffmpeg)
    env = {"HOME": str(home), "CFFIXED_USER_HOME": str(home), "TMPDIR": str(root.parent.parent),
           "PATH": str(tools) + os.pathsep + os.defpath,
           "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", "OKP_MANAGED_TOOLS": "off",
           "OKP_PICTURES_DIR": str(profile / "pictures")}
    if name == "unified-shelf":
        seed_shelf(profile, movie)
    spec_path = root / scenario.name
    shutil.copyfile(scenario, spec_path)

    def launch(video, port=None):
        if port is not None:
            env["OKP_VERIFY_JELLYFIN_PORT"] = str(port)
        # Copies can be padded for validator-pinned reads. Give the app the
        # same bytes the server reads and no unrelated files or sidecars.
        isolated = media / video.name
        shutil.copyfile(video, isolated)
        argv = [str(executable), f"--verify-scenario={spec_path}", f"--verify-fixture={isolated}",
                f"--verify-output={evidence}", f"--verify-profile={profile}",
                f"--verify-appearance={appearance}", f"--verify-zip-source={source_sha}"]
        try:
            with (out / "app.log").open("x") as log:
                return subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                                      env=env, timeout=150, check=False).returncode
        finally:
            for path in evidence.iterdir():
                if (not path.is_symlink() and path.is_file()
                        and (path.name == "app-result.json" or path.suffix == ".png")):
                    shutil.move(path, out / path.name)

    if name in JELLYFIN_MODES or name == "unified-jellyfin-tools":
        spec = importlib.util.spec_from_file_location("history", ROOT / "scripts/verify-jellyfin-history.py")
        history = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(history)
        if name in JELLYFIN_MODES:
            code = history.run_fixture(JELLYFIN_MODES[name], movie, out, appearance, profile, launch, ffmpeg=ffmpeg)
        else:
            code = history.hover.run_fixture(movie, lambda port: launch(movie, port), ffmpeg=ffmpeg, output=out)
    else:
        code = launch(movie)

    return hosted_result(name, out, appearance, code)


def hosted_result(name, out, appearance, code):
    """Require the actual window, native verdict and captures, both here and after artifact download."""
    result = json.loads((out / "app-result.json").read_text())
    result["exit_code"] = code
    if result.get("status") in ("blocked_environment", "error"):
        result.setdefault("appearance", appearance)
        return result
    if (code, result.get("status")) not in ((0, "passed"), (1, "failed")):
        raise ValueError("App verdict disagrees with the process or the loopback fixture")
    if result["verified_zip_scenario"] != name:
        raise ValueError("Native verifier did not validate this ZIP scenario")
    if name in JELLYFIN_MODES or name == "unified-jellyfin-tools":
        result["fixture_result_sha256"] = hashlib.sha256((out / "fixture-result.json").read_bytes()).hexdigest()
    if result["appearance"] != appearance or result["window_backing_scale"] != 2:
        raise ValueError("Expected the requested appearance in a native 2x window")
    if not isinstance(result.get("checkpoints"), list) or not isinstance(result.get("interaction_checks", []), list):
        raise ValueError("Malformed native observations")
    if result["status"] == "passed":
        if result["assertion_failures"] != [] or not any(
                check["name"] == HOSTED[name] for check in result["interaction_checks"]):
            raise ValueError("Missing or failed native interaction")

    # Swift reports named utility captures and a timing-only Trickplay
    # observation. Only the former belong in the hosted PNG manifest.
    images = []
    measured_hover = False
    for point in result["checkpoints"]:
        if point["name"] == "jellyfin-trickplay" and name == "unified-jellyfin-tools":
            measured_hover = all(point[key] >= 0 for key in ("first_ms", "same_sheet_ms", "cached_ms"))
            result.setdefault("interaction_checks", []).append(point)
            continue
        path = out / (point["name"] + ".png")
        if (path.parent != out or path.is_symlink() or not path.stat().st_size
                or point["capture"] not in ("app_content_2x", "app_composite_2x", "window_compositor_2x")):
            raise ValueError("Unexpected unified capture")
        images.append({**point, "png": path.relative_to(out.parent).as_posix(),
                       "png_sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
    if result["status"] == "passed":
        if name != "unified-finder" and not images:
            raise ValueError("Missing native captures")
        if name == "unified-jellyfin-tools" and not measured_hover:
            raise ValueError("Missing Trickplay measurements")
    result["checkpoints"] = images
    return result


# These isolated subsets never paste into, clear or read the system clipboard.
# The existing verifier asserts decoded frames and the original watch identity.
WEB_STEPS = {
    "open-direct-url": ("open_url_open_sheet", "open_url_submit_direct", "open_url_invalid_preserves"),
    "open-youtube": ("youtube_missing_tooling", "youtube_resolve_and_play", "youtube_private_and_stale"),
}


SCENARIOS = (*HOSTED, *WEB_STEPS)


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
    media.mkdir(mode=0o700)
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
    (profile / "data").mkdir(mode=0o700)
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

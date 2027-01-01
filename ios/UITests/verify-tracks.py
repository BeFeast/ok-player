#!/usr/bin/env python3
"""Run TrackPickerTests in an iPhone Simulator against a pretend Apple TV on loopback.

Usage: verify-tracks.py DEVICE PROGRAM [XCODEBUILD ARGUMENT ...]

The same preparation as verify-home.py. The app is removed from the Simulator first.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
from threading import Thread

IOS = Path(__file__).resolve().parents[1]


def main():
    if len(sys.argv) < 3 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    device, program, *arguments = sys.argv[1:]
    subprocess.run(["xcrun", "simctl", "bootstatus", device, "-b"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["xcrun", "simctl", "uninstall", device, "com.befeast.okplayer.remote"], check=False)
    # Another sound takes as long as opening a film, so that the test can see it under way.
    player = subprocess.Popen([program, "player", "--name", "Test TV", "--platform", "tvos", "--code", "KTWZBX",
                               "--set", '{"opening":4}', "--exit-with-stdin"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    port = json.loads(player.stdout.readline())["port"]
    Thread(target=lambda: [None for _ in player.stdout], daemon=True).start()
    try:
        env = dict(os.environ, TEST_RUNNER_OKP_TRACKS_PLAYER=f"127.0.0.1:{port}")
        return subprocess.run(
            ["xcodebuild", "-project", "OKPlayerRemote.xcodeproj", "-scheme", "OKPlayerRemote", "-configuration", "Debug",
             "-destination", f"id={device}", "-only-testing:OKPlayerRemoteUITests/TrackPickerTests",
             "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *arguments, "test"], cwd=IOS, env=env).returncode
    finally:
        player.stdin.close()
        player.wait(10)


if __name__ == "__main__":
    sys.exit(main())

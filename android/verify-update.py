#!/usr/bin/env python3
"""Update the app from pairing version 1 to 2 on an Android TV emulator, with a phone of each.

Usage: verify-update.py --phone PROGRAM --serial emulator-5554 --old APK --app APK --test APK

APK --old is a version from before 0.2.0, and both packages need the same signature. The rest is
as in verify-remote.py. With --shipped for release packages it leaves out the film and the files.
"""
import argparse
import importlib.util
from http.server import ThreadingHTTPServer
from pathlib import Path
import re
import sys
import tempfile
import uuid

SPEC = importlib.util.spec_from_file_location("remote", Path(__file__).with_name("verify-remote.py"))
remote = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(remote)
APP, check, wait_until, tv = remote.APP, remote.check, remote.wait_until, remote.tv


def starts(emulator, name):
    """Cold, as Android counts it until the first picture."""
    times = [int(re.search(r"TotalTime: (\d+)", emulator.run(
        "shell", "am", "start", "-S", "-W", "-n", f"{APP}/.MainActivity"))[1]) for _ in range(5)]
    print(f"TIME cold start of the {name} app {sorted(times)[2]} ms (of 5, {min(times)} to {max(times)})", flush=True)
    emulator.run("shell", "am", "force-stop", APP)


def pair_by_version_1(phone, emulator):
    """What the iPhone app did before version 2, in the clear."""
    client = phone.run("status")["client_id"]
    status, asked = phone.ask("/v1/pair", {"client_id": client, "client_name": "Old iPhone", "method": "code"},
                              channel="plain", signature="none")
    check(status == 202, "the old app is asked for a code")
    step = emulator.step("readTheCode")
    code = step.told("code")
    check(re.fullmatch("[0-9]{6}", code), "the old app shows six digits")
    status, _ = phone.ask("/v1/pair/confirm", {"pairing_id": asked["pairing_id"], "code": code},
                          channel="plain", signature="none")
    check(status == 200 and phone.run("status")["version"] == 1, "a phone pairs by version 1")
    step.done()
    emulator.secrets.append(("the old phone's token", remote.json.loads(phone.keep.read_text())["token"]))


def listens_in_the_clear(phone):
    try:
        return phone.ask("/v1/info", channel="plain", signature="none")[0] == 200
    except (OSError, ValueError):
        return False


def update(emulator, app, answers):
    """Android ends the app, and the service comes back by itself."""
    before = emulator.run("shell", "pidof", APP).strip()
    emulator.run("install", "-r", str(app))
    wait_until("after the update it answers without anybody opening it",
               lambda: emulator.run("shell", "pidof", APP, check=False).strip() not in ("", before) and answers(), 90)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--phone", required=True, help="the program okp-remote-check")
    parser.add_argument("--serial", required=True)
    for package in ("--old", "--app", "--test"):
        parser.add_argument(package, type=Path, required=True)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--shipped", action="store_true")
    args = parser.parse_args()
    if not args.serial.startswith("emulator-"):
        parser.error("only an emulator: this replaces the app")
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), remote.Jellyfin) as server:
        remote.serve(args, server, Path(folder))
        emulator = remote.prepare(args, server, args.old)
        starts(emulator, "old")
        old = tv.Phone(args.phone, emulator.port, Path(folder) / "old.json")
        new = tv.Phone(args.phone, emulator.port, Path(folder) / "new.json")
        step = emulator.step("signInAndTurnOn", server=f"http://127.0.0.1:{server.server_port}")
        step.told("settings")
        step.done()
        emulator.run("shell", "appops", "set", APP, "SYSTEM_ALERT_WINDOW", "allow")
        wait_until("the old app answers", lambda: listens_in_the_clear(old))
        pair_by_version_1(old, emulator)
        check(old.ask("/v1/state")[0] == 200, "its signed request is accepted")
        check("secure" not in old.ask("/v1/info")[1], "the old app knows no TLS")
        remote.how_fast(old, emulator.port, 1)
        emulator.step("closeTheApp").done()

        update(emulator, args.app, lambda: listens_in_the_clear(old))
        check(old.ask("/v1/state")[0] == 200, "the phone of version 1 still works after the update")
        info = old.ask("/v1/info")[1]
        check((info["secure"], info["paired"]) == ([2], True), "the new app tells it that TLS works here")
        status, reply = old.ask("/v1/pair", {"client_id": str(uuid.uuid4()), "client_name": "x", "method": "code"},
                                channel="plain", signature="none")
        check((status, reply["error"]["code"]) == (403, "update_needed"), "nobody pairs by version 1 any more")
        identity = None if args.shipped else remote.has_its_own_identity(emulator)
        remote.how_fast(old, emulator.port, 1)
        if not args.shipped:
            wait_until("it signs in by itself", lambda: old.ask("/v1/browse?node=jellyfin.movies")[0] == 200, 60)
            films = old.ask("/v1/browse?node=jellyfin.movies")[1]["items"]
            film = next(item["id"] for item in films if item["title"] == "Last Local")
            remote.plays(old, "the phone of version 1 plays a film", film)
            check(old.command("stop")["status"] == "idle", "and stops it")
            emulator.step("closeTheApp").done()
        remote.pair(new, emulator)
        emulator.step("closeTheApp").done()
        remote.how_fast(new, emulator.port, 2)
        check(old.ask("/v1/state")[0] == 200, "both phones work side by side")
        check(new.ask("/v1/state", channel="plain")[0] == 401, "the new one not without TLS")

        update(emulator, args.app, lambda: remote.listens(new))
        check(new.ask("/v1/state")[0] == old.ask("/v1/state")[0] == 200, "both work after one more update")
        if identity:
            check(emulator.identity() == identity, "with the same certificate, which was not written again")
        remote.pair(old, emulator)
        check(old.run("status")["version"] == 2, "the old phone pairs once more, by version 2")
        check(new.ask("/v1/state")[0] == 200, "and the other one stays paired")
        emulator.step("closeTheApp").done()
        emulator.look_for_secrets("after both updates")
        starts(emulator, "new")
        print("PASSED", flush=True)
        server.film.stop()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())

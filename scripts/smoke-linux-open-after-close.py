#!/usr/bin/env python3
"""Open a file during the old player's queue flush (#1651).

Uses the supplied DISPLAY (or Xvfb), a private D-Bus session and a fresh profile.
The preload shim slows real queue I/O; no player code is replaced. Logs remain
in the supplied output directory, including on failure.
A stand-in then plays the last moment of a close: it has the player's name on the bus, but
no object behind it, and leaves once a launch has asked it twice.
OKP_SMOKE_OPEN_DELAY_SECONDS can move the launch nearer the end of the flush. Exits with 75
when the old player was gone before the launch, so that nothing is known.
"""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time


def wait_for(description, condition, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return
        time.sleep(0.02)
    raise AssertionError(description)


# The player waits 1.5 s for the queue, and one of them is held here. A disk that takes this much of
# the rest is to blame for a queue that was too late, and not the player.
SLOW_DISK_SECONDS = 0.3
VAAPI_PREFETCH_STARTED = "VA-API prefetch started"


def free_directory(output):
    """`output`, or one beside it. ci-check.sh runs the same command again after status 75, and what the
    first try has left there tells how slow the machine was."""
    directory, number = output, 1
    while directory.exists():
        number += 1
        directory = output.with_name(f"{output.name}-{number}")
    return directory


def disk_took(log, ended):
    """How long the real flush of the queue took, or how long it had when the player ended. None when
    the player did not even wait for it to begin."""
    began = re.search(r"queue flush reached the disk at ([\d.]+)", log)
    done = re.search(r"queue flush completed at ([\d.]+)", log)
    return began and (float(done[1]) if done else ended) - float(began[1])


def saved_files(config):
    """The files of the queue that the next start would find. Empty when there is none."""
    try:
        return json.loads((config / "queue-resume.json").read_text())["paths"]
    except FileNotFoundError:
        return []


def run(binary, output):
    config = output / "config" / "ok-player"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        '{"version":2,"playback":{"auto_advance":false},'
        '"updates":{"auto_check":false}}'
    )
    shim = output / "slow-queue.c"
    shim.write_text(r'''
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static void sleep_for(double seconds) {
    struct timespec delay = {(time_t)seconds, (long)((seconds - (time_t)seconds) * 1e9)};
    nanosleep(&delay, NULL);
}
/* The clock of time.monotonic() in Python. */
static double now(void) {
    struct timespec at;
    clock_gettime(CLOCK_MONOTONIC, &at);
    return at.tv_sec + at.tv_nsec / 1e9;
}
int fsync(int fd) {
    static int (*real_fsync)(int);
    if (!real_fsync) real_fsync = dlsym(RTLD_NEXT, "fsync");
    char link[64], path[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t size = readlink(link, path, sizeof path - 1);
    int queue = 0;
    if (size >= 0) {
        path[size] = '\0';
        if (strstr(path, "/ok-player/.tmp")) {
            queue = 1;
            fprintf(stderr, "queue flush held for one second\n");
            sleep_for(1);
            fprintf(stderr, "queue flush reached the disk at %.3f\n", now());
            const char *slow = getenv("OKP_SMOKE_SLOW_DISK_SECONDS");
            if (slow) sleep_for(atof(slow));
        }
    }
    int result = real_fsync(fd);
    if (queue && result == 0) fprintf(stderr, "queue flush completed at %.3f\n", now());
    return result;
}
''')
    preload = output / "slow-queue.so"
    subprocess.run(["cc", "-shared", "-fPIC", "-o", preload, shim, "-ldl"], check=True)
    leaving_source = output / "leaving.c"
    leaving_source.write_text(r'''
#include <gio/gio.h>

static GDBusMessage *asked(GDBusConnection *bus, GDBusMessage *message, gboolean incoming,
                           gpointer data) {
    if (incoming && g_dbus_message_get_message_type(message) == G_DBUS_MESSAGE_TYPE_METHOD_CALL)
        g_printerr("asked\n");
    return message;
}
static void on_bus(GDBusConnection *bus, const char *name, gpointer data) {
    g_dbus_connection_add_filter(bus, asked, NULL, NULL);
}
static void on_name(GDBusConnection *bus, const char *name, gpointer data) {
    g_printerr("has the name\n");
}
int main(void) {
    g_bus_own_name(G_BUS_TYPE_SESSION, "com.befeast.okplayer", G_BUS_NAME_OWNER_FLAGS_NONE,
                   on_bus, on_name, NULL, NULL, NULL);
    g_main_loop_run(g_main_loop_new(NULL, FALSE));
}
''')
    leaving = output / "leaving"
    flags = subprocess.run(["pkg-config", "--cflags", "--libs", "gio-2.0"],
                           check=True, text=True, capture_output=True).stdout.split()
    subprocess.run(["cc", "-o", leaving, leaving_source, *flags], check=True)
    media = output / "media"
    media.mkdir()
    first = media / "first.mkv"
    subprocess.run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
        "testsrc2=s=320x180:r=24:d=60", "-an", "-c:v", "libx264",
        "-threads", "2", "-preset", "ultrafast", first,
    ], check=True)
    other = media / "other.mkv"
    other.hardlink_to(first)
    next_dir = output / "next"
    next_dir.mkdir()
    next_file = next_dir / "next film é.mkv"
    next_file.hardlink_to(first)
    # An openable card selects the startup prefetch path. With no renderD
    # entries, the probe returns before loading libva or opening a render node.
    dri = output / "dri"
    dri.mkdir()
    (dri / "card0").touch()
    environment = dict(
        os.environ,
        XDG_CONFIG_HOME=str(output / "config"),
        XDG_STATE_HOME=str(output / "state"),
        XDG_CACHE_HOME=str(output / "cache"),
        GDK_BACKEND="x11", GSK_RENDERER="cairo", GTK_A11Y="none",
        WAYLAND_DISPLAY="okp-smoke-unused-wayland",
        OKP_TEST_DRI_DEVICE_ROOT=str(dri),
        LIBGL_ALWAYS_SOFTWARE="1", OKP_SKIP_UPDATE_CHECK="1",
        OKP_SKIP_OPEN_INSTALLER="1", OKP_SKIP_DEB_SELF_INSTALL="1",
        OKP_DEBUG_WINDOW_FIT="1", OKP_DEBUG_PLAYLIST_SMOKE="1",
        LD_PRELOAD=str(preload),
    )
    processes = []
    logs = []

    def start(name, args, cwd=None, program=binary):
        path = output / (name + ".log")
        log = path.open("w")
        logs.append(log)
        process = subprocess.Popen(
            [program, *args], cwd=cwd, env=environment,
            stdout=log, stderr=subprocess.STDOUT,
        )
        processes.append(process)
        return process, path

    def loaded(path, filename, count):
        return f"file-loaded {filename} index=0 count={count}" in path.read_text()

    def windows(process):
        result = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--pid", str(process.pid)],
            text=True, capture_output=True,
        )
        return result.stdout.split()

    def property_value(name):
        result = subprocess.run([
            "gdbus", "call", "--session", "--timeout", "2",
            "--dest", "org.mpris.MediaPlayer2.okplayer",
            "--object-path", "/org/mpris/MediaPlayer2",
            "--method", "org.freedesktop.DBus.Properties.Get",
            "org.mpris.MediaPlayer2.Player", name,
        ], text=True, capture_output=True, timeout=3)
        return result.stdout if result.returncode == 0 else ""

    def position():
        value = re.search(r"int64 (-?\d+)", property_value("Position"))
        return int(value[1]) if value else -1

    try:
        old, old_log = start("old", [str(first), str(other)])
        wait_for("the original queue did not load", lambda: loaded(old_log, first.name, 2))
        wait_for("the original window did not appear", lambda: windows(old))
        wait_for("the original file did not play", lambda:
                 "'Playing'" in property_value("PlaybackStatus") and position() > 0)
        # SIGTERM uses the player's close-request handler, including in Xvfb
        # without a window manager to translate Alt+F4 into a close request.
        old.terminate()
        wait_for("the original window did not close", lambda:
                 "window close lifecycle: window hidden" in old_log.read_text())
        wait_for("the old queue writer did not start", lambda:
                 "queue flush held for one second" in old_log.read_text())
        wait_for("the old window stayed visible during shutdown", lambda: not windows(old))
        time.sleep(float(os.environ.get("OKP_SMOKE_OPEN_DELAY_SECONDS", "0.2")))
        if old.poll() is not None:
            print("The machine was too slow: the old player had already gone", flush=True)
            sys.exit(75)
        new, new_log = start("new", [next_file.name], cwd=next_dir)
        print("Opened a relative Unicode filename during the old process's queue flush", flush=True)
        # The player does not wait for a slow flush to end (#1834), but the queue is in its place before it
        # goes. The new one puts its own there later, so this looks while the old one is still here.
        saved = []
        deadline = time.monotonic() + 10
        while old.poll() is None and time.monotonic() < deadline:
            saved = saved or saved_files(config)
            time.sleep(0.005)
        assert old.wait(timeout=1) == 0, "the original player failed during shutdown"
        said = old_log.read_text()
        lost = (saved or saved_files(config)) != [str(first), str(other)]
        late = "Background file work did not stop" in said
        took = disk_took(said, time.monotonic())
        shown = "an unknown time" if took is None else f"{took:.3f} s"
        print(f"The disk took {shown} for the queue", flush=True)
        if (lost or late) and took is not None and took >= SLOW_DISK_SECONDS:
            print(f"The machine was too slow: the disk took {took:.3f} s for the queue", flush=True)
            sys.exit(75)
        assert not lost, f"shutdown lost the queue: {saved}"
        assert not late, f"the old player gave up, and the disk took {took} s for the queue"
        wait_for("the new file was lost when the old player quit", lambda:
                 loaded(new_log, next_file.name, 1), timeout=10)
        assert new.poll() is None, "the new player exited"
        assert "GLib-GIO-CRITICAL" not in new_log.read_text()
        assert not loaded(old_log, next_file.name, 1), "the dying player accepted the new file"
        wait_for("the new player has no visible window", lambda: windows(new))
        wait_for("the new file opened but did not play", lambda:
                 "'Playing'" in property_value("PlaybackStatus") and position() >= 0)
        initial = position()
        assert initial >= 0
        wait_for("the new file's playback position did not advance", lambda:
                 position() >= initial + 300_000)
        print("PASS: the old queue was saved; new file is Playing and its position advances",
              flush=True)

        # Ordinary second-instance delivery must still reuse the live player.
        assert old_log.read_text().count(VAAPI_PREFETCH_STARTED) == 1
        assert new_log.read_text().count(VAAPI_PREFETCH_STARTED) == 1
        forwarded, forwarded_log = start("forwarded", [str(first), str(other)])
        assert forwarded.wait(timeout=10) == 0
        wait_for("normal forwarding stopped working", lambda: loaded(new_log, first.name, 2))
        assert new.poll() is None
        assert VAAPI_PREFETCH_STARTED not in forwarded_log.read_text(), (
            "forwarding process started VA-API prefetch"
        )
        print("PASS: primary startups prefetch VA-API and forwarding skips it", flush=True)

        new.terminate()
        assert new.wait(timeout=10) == 0, "the second player failed during shutdown"
        stand_in, asked = start("leaving", [], program=str(leaving))
        wait_for("the stand-in did not get the player's name", lambda:
                 "has the name" in asked.read_text())
        late, late_log = start("late", [next_file.name], cwd=next_dir)
        wait_for("the launch gave up on a player that was leaving", lambda:
                 asked.read_text().count("asked") >= 2)
        assert not windows(late), "a player opened beside the one that had the name"
        stand_in.kill()
        wait_for("the file was lost in the last moment of the close", lambda:
                 loaded(late_log, next_file.name, 1))
        wait_for("the file opened after the last moment but did not play", lambda:
                 "'Playing'" in property_value("PlaybackStatus") and position() > 0)
        print("PASS: a launch outlives the last moment of a close", flush=True)
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        for log in logs:
            log.close()


if __name__ == "__main__":
    session = sys.argv[1:2] == ["--session"]
    args = sys.argv[2:] if session else sys.argv[1:]
    if len(args) != 2:
        sys.exit("Usage: smoke-linux-open-after-close.py BINARY NEW_OUTPUT_DIRECTORY")
    binary, output = (Path(arg).resolve() for arg in args)
    if session:
        run(str(binary), output)
    else:
        output = free_directory(output)
        command = ["dbus-run-session", "--", sys.executable, str(Path(__file__).resolve()),
                   "--session", str(binary), str(output)]
        if not os.environ.get("DISPLAY"):
            command = ["xvfb-run", "-a", *command]
        sys.exit(subprocess.call(command))

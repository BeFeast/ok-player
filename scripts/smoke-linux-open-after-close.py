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
#include <string.h>
#include <time.h>
#include <unistd.h>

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
            struct timespec delay = {1, 0};
            nanosleep(&delay, NULL);
        }
    }
    int result = real_fsync(fd);
    if (queue && result == 0) fprintf(stderr, "queue flush completed\n");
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
    environment = dict(
        os.environ,
        XDG_CONFIG_HOME=str(output / "config"),
        XDG_STATE_HOME=str(output / "state"),
        XDG_CACHE_HOME=str(output / "cache"),
        GDK_BACKEND="x11", GSK_RENDERER="cairo", GTK_A11Y="none",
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
        assert old.wait(timeout=10) == 0, "the original player failed during shutdown"
        assert "queue flush completed" in old_log.read_text(), "shutdown lost the queue flush"
        assert "Background file work did not stop" not in old_log.read_text()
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
        print("PASS: old queue flush completed; new file is Playing and its position advances",
              flush=True)

        # Ordinary second-instance delivery must still reuse the live player.
        forwarded, _ = start("forwarded", [str(first), str(other)])
        assert forwarded.wait(timeout=10) == 0
        wait_for("normal forwarding stopped working", lambda: loaded(new_log, first.name, 2))
        assert new.poll() is None
        print("PASS: forwarding to the live player still replaces its queue", flush=True)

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
        command = ["dbus-run-session", "--", sys.executable, str(Path(__file__).resolve()),
                   "--session", str(binary), str(output)]
        if not os.environ.get("DISPLAY"):
            command = ["xvfb-run", "-a", *command]
        sys.exit(subprocess.call(command))

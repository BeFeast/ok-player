#!/usr/bin/env python3
"""Open a file during the old player's queue flush (#1651).

Uses the supplied DISPLAY (or Xvfb), a private D-Bus session and a fresh profile.
The preload shim slows real queue I/O; no player code is replaced. Logs remain
in the supplied output directory, including on failure.
A stand-in then plays the last moment of a close: it has the player's name on the bus, but
no object behind it, and leaves once a launch has asked it twice.
OKP_SMOKE_OPEN_DELAY_SECONDS can move the launch nearer the end of the flush. Exits with 75
when the old player was gone before the launch, so that nothing is known.
OKP_SMOKE_SLOW_CLOSE=resume or handoff stalls the queue write itself for five
seconds and checks either a plain restart or an explicit open during the write.
The update mode starts the replacement with the play-on permission during that write.
The stalled modes keep a previous queue on disk and hold the new write for one minute.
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
    slow_close = os.environ.get("OKP_SMOKE_SLOW_CLOSE", "")
    assert slow_close in ("", "resume", "handoff", "update", "stalled", "stalled-restart")
    stalled = slow_close in ("stalled", "stalled-restart")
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
static int is_queue(int fd) {
    char link[64], path[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t size = readlink(link, path, sizeof path - 1);
    if (size < 0) return 0;
    path[size] = '\0';
    return strstr(path, "/ok-player/.tmp") != NULL;
}
ssize_t write(int fd, const void *bytes, size_t size) {
    ssize_t (*real_write)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    const char *mode = getenv("OKP_SMOKE_SLOW_CLOSE");
    if (mode && *mode && is_queue(fd)) {
        fprintf(stderr, "queue write started at %.3f\n", now());
        sleep_for(!strncmp(mode, "stalled", 7) ? 60 : 5);
        ssize_t result = real_write(fd, bytes, size);
        fprintf(stderr, "queue write returned at %.3f\n", now());
        return result;
    }
    return real_write(fd, bytes, size);
}
int fsync(int fd) {
    static int (*real_fsync)(int);
    if (!real_fsync) real_fsync = dlsym(RTLD_NEXT, "fsync");
    const char *mode = getenv("OKP_SMOKE_SLOW_CLOSE");
    int queue = (!mode || !*mode) && is_queue(fd);
    if (queue) {
        fprintf(stderr, "queue flush held for one second\n");
        sleep_for(1);
        fprintf(stderr, "queue flush reached the disk at %.3f\n", now());
        const char *slow = getenv("OKP_SMOKE_SLOW_DISK_SECONDS");
        if (slow) sleep_for(atof(slow));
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

    def start(name, args, cwd=None, program=binary, slow=True, **extra_env):
        path = output / (name + ".log")
        log = path.open("w")
        logs.append(log)
        env = dict(environment, **extra_env)
        if not slow:
            env.pop("LD_PRELOAD")
        process = subprocess.Popen(
            [program, *args], cwd=cwd, env=env,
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
        queue_path = config / "queue-resume.json"
        if stalled:
            prior, prior_log = start("prior", [str(next_file)], slow=False)
            wait_for("the previous queue did not load", lambda: loaded(prior_log, next_file.name, 1))
            wait_for("the previous file did not play", lambda: position() > 0)
            prior.terminate()
            assert prior.wait(timeout=8) == 0
            assert saved_files(config) == [str(next_file)]
            prior_bytes = queue_path.read_bytes()

        old, old_log = start("old", [str(first), str(other)])
        wait_for("the original queue did not load", lambda: loaded(old_log, first.name, 2))
        wait_for("the original window did not appear", lambda: windows(old))
        wait_for("the original file did not play", lambda:
                 "'Playing'" in property_value("PlaybackStatus") and position() > 0)
        # SIGTERM uses the player's close-request handler, including in Xvfb
        # without a window manager to translate Alt+F4 into a close request.
        if stalled:
            # An explicit open normally consumes previous queues. Restore a known document
            # after that open, so the stalled writer has an existing document to replace.
            queue_path.write_bytes(prior_bytes)
        pressed = int(time.time())
        close_started = time.monotonic()
        old.terminate()
        wait_for("the original window did not close", lambda:
                 "window close lifecycle: window hidden" in old_log.read_text())
        if slow_close:
            wait_for("the queue write did not reach the disk", lambda:
                     "queue write started" in old_log.read_text())
            if stalled:
                assert old.poll() is None, "the old player exited before the new launch"
                assert queue_path.read_bytes() == prior_bytes
                restart_env = {"OKP_RESTART_AWAIT_PRIMARY": "1"} if slow_close == "stalled-restart" else {}
                launch_started = time.monotonic()
                resumed, resumed_log = start("resumed", [], slow=False, **restart_env)
                try:
                    status = old.wait(timeout=max(0, close_started + 8 - time.monotonic()))
                except subprocess.TimeoutExpired as error:
                    raise AssertionError("the old player exceeded 8 s during the 60 s write") from error
                close_elapsed = time.monotonic() - close_started
                assert status == 0, "the old player failed during shutdown"
                assert "queue write returned" not in old_log.read_text()
                wait_for("the new launch did not show a window within 10 s", lambda: windows(resumed),
                         timeout=launch_started + 10 - time.monotonic())
                launch_elapsed = time.monotonic() - launch_started
                wait_for("the new launch did not restore the previous queue", lambda:
                         loaded(resumed_log, next_file.name, 1))
                print(f"PASS: 60 s write stalled; old player exited in {close_elapsed:.3f} s; "
                      f"new window in {launch_elapsed:.3f} s; previous queue restored", flush=True)
            elif slow_close == "update":
                replaced, replaced_log = start("replacement", [f"--play-on={pressed}"], slow=False)
                wait_for("the update did not reopen the queue it waited for", lambda:
                         loaded(replaced_log, first.name, 2), timeout=10)
                wait_for("the update did not resume playing", lambda:
                         "'Playing'" in property_value("PlaybackStatus") and position() > 0)
                assert windows(replaced), "the replacement did not show a window"
                assert old.wait(timeout=1) == 0
                assert "queue write returned" in old_log.read_text()
                print("PASS: the update waited for the five-second write and continued playing",
                      flush=True)
            elif slow_close == "resume":
                assert old.wait(timeout=12) == 0
                saved = saved_files(config)
                resumed, resumed_log = start("resumed", [], slow=False)
                wait_for("the next launch did not show a window", lambda: windows(resumed))
                if not saved:
                    # Read the visible application's MPRIS state on the empty-start path.
                    wait_for("the next launch did not expose playback status", lambda:
                             "'Stopped'" in property_value("PlaybackStatus"))
                    print("The next launch sees an empty queue and Stopped", flush=True)
                assert saved == [str(first), str(other)], f"next launch found {saved}"
                wait_for("the next launch did not restore the saved queue", lambda:
                         loaded(resumed_log, first.name, 2))
                assert "queue write returned" in old_log.read_text()
                print("PASS: the next launch restored both rows after a five-second write",
                      flush=True)
            else:
                new, new_log = start("new", [next_file.name], cwd=next_dir, slow=False)
                wait_for("the file open waited for the slow queue write", lambda:
                         loaded(new_log, next_file.name, 1), timeout=4)
                assert "queue write returned" not in old_log.read_text()
                wait_for("the new file did not play", lambda:
                         "'Playing'" in property_value("PlaybackStatus") and position() > 0)
                print("PASS: the relative Unicode file opens while the queue write is stalled",
                      flush=True)
            return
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
        output = free_directory(output)
        command = ["dbus-run-session", "--", sys.executable, str(Path(__file__).resolve()),
                   "--session", str(binary), str(output)]
        if not os.environ.get("DISPLAY"):
            command = ["xvfb-run", "-a", *command]
        sys.exit(subprocess.call(command))

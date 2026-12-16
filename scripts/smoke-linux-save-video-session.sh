#!/usr/bin/env bash
# Save video through the session's Save Video coordinator and yt-dlp worker, end to end
# (#993).
#
# Plays a direct loopback HTTP video in the real player under a virtual display, with the
# replay cache off, and starts Save video once it plays (the More menu's "Save video" row).
# The save picker is replaced by OKP_SAVE_VIDEO_DESTINATION_DIR. Two runs:
#   save    a stand-in yt-dlp answers the VOD probe and fetches the clip from the loopback
#           server; the shell shows the download stages, the copy lands under the suggested
#           .mkv name and the toast says "Video saved to ...";
#   cancel  the stand-in writes a partial file and never finishes; Escape on the progress
#           window cancels: the toast says "Save canceled", the stand-in's process group is
#           gone and nothing is left in the destination folder.
# The app prints each stage and toast under OKP_DEBUG_INTERACTIONS, and each step of the
# launch on the way to playing (`load-step=`, #1276), so a run that never plays names
# where it stopped. OKP_SMOKE_STALL_HOOK, when set, is run as `HOOK <app pid> <out dir>`
# before a launch that missed its first deadline is stopped (for example to dump stacks).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-save-video-session-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session ffmpeg python3 realpath xdotool; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

# Only an empty directory or an earlier output of this smoke is ever cleared.
if [[ -n "$(ls -A "$OUT_DIR" 2>/dev/null)" && ! -f "$OUT_DIR/.okp-smoke-output" ]]; then
  echo "Refusing to clear $OUT_DIR: it is neither empty nor an earlier output of this smoke" >&2
  exit 2
fi
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/www" "$OUT_DIR/save-tools" "$OUT_DIR/cancel-tools" \
  "$OUT_DIR/save-saved" "$OUT_DIR/cancel-saved"
touch "$OUT_DIR/.okp-smoke-output"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=320x180:r=24:d=20' \
  -f lavfi -i 'sine=frequency=440:duration=20' \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 -c:a aac -movflags +faststart \
  "$OUT_DIR/www/clip.mp4"

# Stand-in yt-dlp for the save run: probe, then fetch into <staging>/media.mkv (the
# container Save video asks for), reporting progress the way the worker's template does.
cat >"$OUT_DIR/save-tools/yt-dlp" <<'PY'
#!/usr/bin/env python3
import json, os, sys, urllib.request

args = sys.argv[1:]
url = args[-1]
if "--dump-single-json" in args:
    print(json.dumps({"_type": "video", "title": "Save smoke", "duration": 20,
                      "is_live": False, "url": url}))
    raise SystemExit(0)
staging = args[args.index("--paths") + 1]
out = os.path.join(staging, "media.mkv")
with urllib.request.urlopen(url, timeout=20) as response:
    body = response.read()
half = len(body) // 2
with open(out + ".part", "wb") as handle:
    handle.write(body[:half])
print("OKP-PROGRESS\t%d\t%d\tNA" % (half, len(body)), flush=True)
with open(out + ".part", "ab") as handle:
    handle.write(body[half:])
os.rename(out + ".part", out)
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "downloads.log"), "a") as log:
    log.write(url + "\n")
print("OKP-PROGRESS\t%d\t%d\tNA" % (len(body), len(body)), flush=True)
print("OKP-OUTPUT\t" + json.dumps(out), flush=True)
PY

# Stand-in yt-dlp for the cancel run: probe, write a partial file, record its pid, hang.
cat >"$OUT_DIR/cancel-tools/yt-dlp" <<'PY'
#!/usr/bin/env python3
import json, os, sys, time

args = sys.argv[1:]
url = args[-1]
if "--dump-single-json" in args:
    print(json.dumps({"_type": "video", "title": "Save smoke", "duration": 20,
                      "is_live": False, "url": url}))
    raise SystemExit(0)
staging = args[args.index("--paths") + 1]
with open(os.path.join(staging, "media.mkv.part"), "wb") as handle:
    handle.write(b"partial")
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "pid"), "w") as handle:
    handle.write(str(os.getpid()))
print("OKP-PROGRESS\t7\t100\tNA", flush=True)
while True:
    time.sleep(1)
PY
chmod +x "$OUT_DIR/save-tools/yt-dlp" "$OUT_DIR/cancel-tools/yt-dlp"
# The app's whole PATH is one of these folders, so a yt-dlp installed on the host is never
# found; the stand-ins still find their interpreter.
ln -s "$(command -v python3)" "$OUT_DIR/save-tools/python3"
ln -s "$(command -v python3)" "$OUT_DIR/cancel-tools/python3"

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
XDOTOOL="$(command -v xdotool)"

export GDK_BACKEND=x11
export GDK_DEBUG=no-portals
export GSK_RENDERER=cairo
export GIO_USE_PORTALS=0
export GTK_USE_PORTAL=0
# Local files only: otherwise GIO activates gvfsd on the private bus, and gvfsd prints
# "A connection to the bus can't be made" when that bus goes away after the verdict.
export GIO_USE_VFS=local
export GTK_A11Y=none
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export LIBGL_ALWAYS_SOFTWARE=1
export OKP_DISABLE_MPRIS=1
# No desktop audio service here: listing PipeWire devices can stall the engine at
# startup (#1276), and this smoke plays through the null audio output anyway.
export OKP_DISABLE_AUDIO_DEVICES=1
export OKP_SKIP_UPDATE_CHECK=1
# These cases must discover the fixture (or no tool) on PATH, even after
# another session installed a managed copy. Open URL tests first-run installation.
export OKP_MANAGED_TOOLS=off
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_INTERACTIONS=1
export OKP_OPEN_SAVE_VIDEO_AFTER_LOAD=1
export XDG_RUNTIME_DIR="$OUT_DIR/runtime"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"

server_pid=""
app_pid=""
# The app prints its Save video steps on the same monotonic clock (save-video-timing=...),
# so a failure shows whether the smoke's deadline or SIGTERM came before the destination.
monotonic_ms() {
  python3 -c 'import time; print(int(time.monotonic() * 1000))'
}
timing() {
  echo "smoke: $* monotonic_ms=$(monotonic_ms)" >>"$OUT_DIR/smoke-timing.txt"
}
stop_app() {
  [[ -n "$app_pid" ]] || return 0
  timing "${LOG##*/}: SIGTERM"
  kill -TERM "$app_pid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -KILL "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
}
cleanup() {
  stop_app
  [[ -n "$server_pid" ]] && kill "$server_pid" 2>/dev/null || true
}
trap cleanup EXIT

python3 - "$OUT_DIR/www" "$OUT_DIR/http-port" >"$OUT_DIR/http-server.log" 2>&1 <<'PY' &
import functools, http.server, sys
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
with open(sys.argv[2], "w") as port:
    port.write(str(server.server_port))
server.serve_forever()
PY
server_pid=$!
for _ in $(seq 1 40); do
  [[ -s "$OUT_DIR/http-port" ]] && break
  sleep 0.1
done
URL="http://127.0.0.1:$(cat "$OUT_DIR/http-port")/clip.mp4"
echo "$URL" >"$OUT_DIR/url"

LOG=""
wait_for() { # timeout needle
  local deadline=$((SECONDS + $1))
  while ((SECONDS < deadline)); do
    grep -qF -- "$2" "$LOG" 2>/dev/null && return 0
    kill -0 "$app_pid" 2>/dev/null || return 1
    sleep 0.2
  done
  return 1
}

fail() {
  timing "deadline: $*"
  echo "$*" >>"$OUT_DIR/failures.txt"
}

stall_hook() { # name
  [[ -n "${OKP_SMOKE_STALL_HOOK:-}" && -n "$app_pid" ]] || return 0
  kill -0 "$app_pid" 2>/dev/null || return 0
  "$OKP_SMOKE_STALL_HOOK" "$app_pid" "$OUT_DIR/$1-stall" >/dev/null 2>&1 || true
}

launch() { # name
  local name="$1"
  local state="$OUT_DIR/$name-state"
  LOG="$OUT_DIR/$name.log"
  mkdir -p "$state/config/ok-player" "$state/state" "$state/cache"
  # CI runners have no sound card: the null audio output plays in real time without one.
  cat >"$state/config/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false },
  "advanced": { "mpv_conf": "ao=null\n" },
  "online_video": { "replay_cache_enabled": false }
}
JSON
  env PATH="$OUT_DIR/$name-tools" OKP_SAVE_VIDEO_DESTINATION_DIR="$OUT_DIR/$name-saved" \
    XDG_CONFIG_HOME="$state/config" XDG_STATE_HOME="$state/state" XDG_DATA_HOME="$state/data" XDG_CACHE_HOME="$state/cache" \
    "$BINARY" "$URL" >"$LOG" 2>&1 &
  app_pid=$!
}

# 1. Save the playing video.
launch save
if ! wait_for 60 'interaction: save-video-stage=Downloading video'; then
  fail "save: the download never started"
  stall_hook save
elif ! wait_for 60 'interaction: save-video-notice=Video saved to '; then
  fail "save: the video was never saved"
fi
sleep 0.5
stop_app

# 2. Cancel a download that never finishes.
launch cancel
if ! wait_for 60 'interaction: save-video-stage=Downloading video'; then
  fail "cancel: the download never started"
  stall_hook cancel
else
  for _ in $(seq 1 50); do
    [[ -s "$OUT_DIR/cancel-tools/pid" ]] && break
    sleep 0.2
  done
  ls -A "$OUT_DIR/cancel-saved" >"$OUT_DIR/cancel-while-running.txt" 2>/dev/null || true
  dialog_id=""
  for _ in $(seq 1 50); do
    dialog_id="$("$XDOTOOL" search --onlyvisible --name '^Save video$' 2>/dev/null | head -n1 || true)"
    [[ -n "$dialog_id" ]] && break
    sleep 0.2
  done
  if [[ -z "$dialog_id" ]]; then
    fail "cancel: no Save video progress window"
  else
    "$XDOTOOL" windowactivate "$dialog_id" >/dev/null 2>&1 || "$XDOTOOL" windowfocus "$dialog_id" || true
    sleep 0.3
    "$XDOTOOL" key --clearmodifiers Escape
    if ! wait_for 20 'interaction: save-video-notice=Save canceled'; then
      fail "cancel: Escape did not cancel the save"
    fi
  fi
fi
sleep 0.5
if [[ -s "$OUT_DIR/cancel-tools/pid" ]] && kill -0 "$(cat "$OUT_DIR/cancel-tools/pid")" 2>/dev/null; then
  fail "cancel: the stand-in yt-dlp kept running after cancel"
fi
stop_app
trap - EXIT
cleanup

python3 - "$OUT_DIR" <<'PY'
import sys
from pathlib import Path

out = Path(sys.argv[1])
url = (out / "url").read_text().strip()
failures = []
failures_file = out / "failures.txt"
if failures_file.exists():
    failures += failures_file.read_text(encoding="utf-8").splitlines()


def log_lines(name, kind):
    prefix = f"interaction: save-video-{kind}="
    return [
        line[len(prefix):]
        for line in (out / f"{name}.log").read_text(encoding="utf-8", errors="replace").splitlines()
        if line.startswith(prefix)
    ]


source = (out / "www/clip.mp4").read_bytes()
saved = sorted((out / "save-saved").iterdir())
if len(saved) != 1:
    failures.append(f"save: the destination holds {[p.name for p in saved]}")
else:
    if saved[0].suffix != ".mkv":
        failures.append(f"save: saved as {saved[0].name}, expected a .mkv name")
    if saved[0].read_bytes() != source:
        failures.append("save: the saved file differs from the served video")
notices = log_lines("save", "notice")
expected_notices = [f"Video saved to {saved[0].name}"] if len(saved) == 1 else None
if notices != expected_notices:
    failures.append(f"save: the notices were {notices}")
stages = log_lines("save", "stage")
if not any(stage.startswith("Downloading video") for stage in stages):
    failures.append(f"save: no download stage was shown: {stages}")
if not any(stage.startswith("Copying to destination") for stage in stages):
    failures.append(f"save: no copy stage was shown: {stages}")
actions = [line.split("=", 1)[1] for line in
           (out / "save.log").read_text(encoding="utf-8", errors="replace").splitlines()
           if line.startswith("interaction: save-video-action=")]
if not any(action.startswith('prepare result={"prepared"') for action in actions):
    failures.append(f"save: the coordinator never prepared the save: {actions}")
if not any(action.startswith('destination result={"started"') for action in actions):
    failures.append(f"save: the coordinator never started the save: {actions}")
downloads_log = out / "save-tools/downloads.log"
downloads = downloads_log.read_text().splitlines() if downloads_log.exists() else []
if downloads != [url]:
    failures.append(f"save: yt-dlp downloads were {downloads}, expected one of {url}")

while_running = out / "cancel-while-running.txt"
if while_running.exists() and not any(
        name.startswith(".ok-player-save-download-")
        for name in while_running.read_text(encoding="utf-8").split()):
    failures.append("cancel: no staging folder existed while the stand-in ran")
left = sorted(p.name for p in (out / "cancel-saved").iterdir())
if left:
    failures.append(f"cancel: left in the destination folder: {left}")
if "Save canceled" not in log_lines("cancel", "notice"):
    failures.append(f"cancel: the notices were {log_lines('cancel', 'notice')}")

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("save video session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  [[ -f "$OUT_DIR/smoke-timing.txt" ]] && { echo "--- smoke timing ---" >&2; cat "$OUT_DIR/smoke-timing.txt" >&2; }
  for log in save cancel; do
    [[ -f "$OUT_DIR/$log.log" ]] && { echo "--- $log log ---" >&2; grep -E 'load-step|save-video|Save|panic|rror|^signal [0-9]+:' "$OUT_DIR/$log.log" | tail -30 >&2; }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"

#!/usr/bin/env bash
# Export Clip through the session's clip export coordinator, end to end (#993).
#
# Plays a real video under a virtual display and opens Export Clip once it has loaded
# (the same window the More menu's "Export clip/GIF..." row opens). Two runs:
#   export  types 00:02 - 00:05 and presses Return: the session encodes with the real
#           FFmpeg, verifies the result and publishes "Clip Source 00-02 to 00-05.mp4";
#           the window shows the outcome and the toast says "Exported clip (...)";
#           Escape dismisses the job and closes the window.
#   cancel  a stand-in `ffmpeg` that never finishes is first on PATH; Escape during the
#           export cancels it (the window stays), the session kills the process group and
#           removes its partial file; a second Escape closes the window.
# The save picker is replaced by OKP_CLIP_EXPORT_DESTINATION_DIR. Every step must come
# from the coordinator's view and results, which the app logs under OKP_DEBUG_INTERACTIONS.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_SMOKE_WAIT="$ROOT/scripts/smoke-wait.sh" # for the session below
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-clip-export-session-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session ffmpeg ffprobe python3 realpath xdotool; do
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
mkdir -p "$OUT_DIR"
touch "$OUT_DIR/.okp-smoke-output"
mkdir -p "$OUT_DIR/media" "$OUT_DIR/exports" "$OUT_DIR/cancel-exports" "$OUT_DIR/slow-ffmpeg"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=320x180:r=24:d=30' \
  -map 0:v:0 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 -an \
  "$OUT_DIR/media/Clip Source.mkv"
sha256sum "$OUT_DIR/media/Clip Source.mkv" >"$OUT_DIR/source.sha256"

# Stand-in FFmpeg for the cancel run: writes a partial, reports progress, never finishes.
cat >"$OUT_DIR/slow-ffmpeg/ffmpeg" <<'FFMPEG'
#!/bin/sh
for arg in "$@"; do
  last="$arg"
done
printf 'PARTIAL_BYTES' > "$last"
echo "out_time_us=1000000"
echo "progress=continue"
# Far longer than any wait here: an export that ends with this sleep was not cancelled.
sleep 900
FFMPEG
chmod +x "$OUT_DIR/slow-ffmpeg/ffmpeg"

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

source "$OKP_SMOKE_WAIT"
BINARY="$1"
OUT_DIR="$2"

export GDK_BACKEND=x11
export GDK_DEBUG=no-portals
export GSK_RENDERER=cairo
export GIO_USE_PORTALS=0
export GTK_USE_PORTAL=0
export GTK_A11Y=none
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export LIBGL_ALWAYS_SOFTWARE=1
export OKP_DISABLE_MPRIS=1
export OKP_SKIP_UPDATE_CHECK=1
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_INTERACTIONS=1
export OKP_OPEN_CLIP_EXPORT_AFTER_LOAD=1
export XDG_RUNTIME_DIR="$OUT_DIR/runtime"
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false }
}
JSON

app_pid=""
LOG=""
stop_app() {
  [[ -n "$app_pid" ]] || return 0
  kill -TERM "$app_pid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -KILL "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
}
trap stop_app EXIT

line_has_all() { # needle...
  local line
  while IFS= read -r line; do
    local ok=1 needle
    for needle in "$@"; do
      [[ "$line" == *"$needle"* ]] || { ok=0; break; }
    done
    ((ok)) && return 0
  done < <(grep -F -- "$1" "$LOG" 2>/dev/null || true)
  return 1
}
wait_for() { smoke_wait "$*" "$app_pid" line_has_all "$@"; }

dialog_window() {
  within 10 smoke_wait 'the Export Clip window' "$app_pid" \
    xdotool search --onlyvisible --name '^Export Clip$' >/dev/null || return 1
  xdotool search --onlyvisible --name '^Export Clip$' | head -n1
}

keys_to_dialog() {
  local id
  id="$(dialog_window)" || return 1
  xdotool windowactivate "$id" >/dev/null 2>&1 || xdotool windowfocus "$id" || true
  sleep 0.3
  xdotool key --clearmodifiers "$@"
}

type_range() { # start end
  local id
  id="$(dialog_window)" || return 1
  xdotool windowactivate "$id" >/dev/null 2>&1 || xdotool windowfocus "$id" || true
  sleep 0.3
  # The Start field has focus with its text selected when the window opens.
  xdotool key --clearmodifiers ctrl+a
  xdotool type --delay 40 "$1"
  xdotool key --clearmodifiers Tab ctrl+a
  xdotool type --delay 40 "$2"
}

fail() {
  echo "$*" >>"$OUT_DIR/failures.txt"
}

launch() { # name [PATH prefix]
  LOG="$OUT_DIR/$1.log"
  if [[ -n "${2:-}" ]]; then
    env PATH="$2:$PATH" OKP_CLIP_EXPORT_DESTINATION_DIR="$OUT_DIR/$1-exports" \
      "$BINARY" "$OUT_DIR/media/Clip Source.mkv" >"$LOG" 2>&1 &
  else
    env OKP_CLIP_EXPORT_DESTINATION_DIR="$OUT_DIR/exports" \
      "$BINARY" "$OUT_DIR/media/Clip Source.mkv" >"$LOG" 2>&1 &
  fi
  app_pid=$!
}

# 1. Export a real clip.
launch export
if ! wait_for 'interaction: clip-export-dialog=open'; then
  fail "export: Export Clip never opened for the loaded file"
elif ! within 10 wait_for 'interaction: clip-export-view=' '"source_eligible":true' '"ffmpeg_available":true' '"range_ready":true'; then
  fail "export: the session never offered a ready range for the local file"
elif ! type_range 00:02 00:05 \
  || ! within 10 wait_for 'interaction: clip-export-view=' '"evaluated_start_seconds":2.0' '"evaluated_end_seconds":5.0' '"suggested_filename":"Clip Source 00-02 to 00-05.mp4"'; then
  fail "export: the typed range 00:02 - 00:05 never reached the session"
elif ! keys_to_dialog Return \
  || ! within 10 wait_for 'interaction: clip-export-action=start result=' '"started"'; then
  fail "export: Return did not start the export through the session"
elif ! wait_for 'interaction: clip-export-view=' '"state":"completed"'; then
  fail "export: the export never completed"
elif ! within 10 wait_for 'interaction: clip-export-notice=Exported clip'; then
  fail "export: no Exported clip notice"
elif ! keys_to_dialog Escape \
  || ! within 10 wait_for 'interaction: clip-export-action=dismiss result=' '"dismissed"' \
  || ! within 10 wait_for 'interaction: clip-export-dialog=closed'; then
  fail "export: Escape did not dismiss the finished job and close the window"
fi
stop_app

# 2. Cancel a running export.
mkdir -p "$OUT_DIR/cancel-exports"
launch cancel "$OUT_DIR/slow-ffmpeg"
if ! wait_for 'interaction: clip-export-dialog=open'; then
  fail "cancel: Export Clip never opened for the loaded file"
elif ! within 10 wait_for 'interaction: clip-export-view=' '"range_ready":true'; then
  fail "cancel: the session never offered a ready range"
elif ! type_range 00:01 00:20 \
  || ! within 10 wait_for 'interaction: clip-export-view=' '"evaluated_end_seconds":20.0'; then
  fail "cancel: the typed range never reached the session"
elif ! keys_to_dialog Return \
  || ! within 10 wait_for 'interaction: clip-export-action=start result=' '"started"' \
  || ! within 10 wait_for 'interaction: clip-export-view=' '"state":"running"'; then
  fail "cancel: the export never started running"
else
  sleep 1
  ls -A "$OUT_DIR/cancel-exports" >"$OUT_DIR/cancel-while-running.txt" || true
  if ! keys_to_dialog Escape \
    || ! within 10 wait_for 'interaction: clip-export-action=cancel result=' '"cancelling"'; then
    fail "cancel: Escape during the export did not cancel it"
  elif ! within 20 wait_for 'interaction: clip-export-view=' '"state":"cancelled"'; then
    fail "cancel: the export never reported canceled"
  elif ! within 10 wait_for 'interaction: clip-export-notice=Clip export canceled'; then
    fail "cancel: no Clip export canceled notice"
  elif grep -qF 'interaction: clip-export-dialog=closed' "$LOG"; then
    fail "cancel: the first Escape closed the window instead of only canceling"
  elif ! keys_to_dialog Escape || ! within 10 wait_for 'interaction: clip-export-dialog=closed'; then
    fail "cancel: a second Escape did not close the window"
  fi
fi
pgrep -f "$OUT_DIR/slow-ffmpeg/ffmpeg" >"$OUT_DIR/cancel-leftover-processes.txt" || true
stop_app
trap - EXIT

python3 - "$OUT_DIR" <<'PY'
import json
import subprocess
import sys
from pathlib import Path

out = Path(sys.argv[1])
failures = []
failures_file = out / "failures.txt"
if failures_file.exists():
    failures += failures_file.read_text(encoding="utf-8").splitlines()

exports = sorted(p.name for p in (out / "exports").iterdir())
expected = "Clip Source 00-02 to 00-05.mp4"
if exports != [expected]:
    failures.append(f"export: the folder holds {exports}, expected [{expected!r}]")
else:
    probe = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "json",
         str(out / "exports" / expected)],
        capture_output=True, text=True, check=False)
    try:
        duration = float(json.loads(probe.stdout)["format"]["duration"])
    except (KeyError, ValueError, json.JSONDecodeError):
        failures.append(f"export: ffprobe could not read the clip: {probe.stderr.strip()}")
    else:
        if abs(duration - 3.0) > 0.35:
            failures.append(f"export: the clip lasts {duration:.2f} s, expected about 3 s")

log = (out / "export.log").read_text(encoding="utf-8", errors="replace").splitlines()
completed = [line for line in log
             if line.startswith("interaction: clip-export-view=") and '"state":"completed"' in line]
if completed:
    view = json.loads(completed[-1].split("=", 1)[1])
    job = view["job"]
    if not job.get("destination", "").endswith(expected):
        failures.append(f"export: the job names {job.get('destination')!r}")
    if job.get("actual_duration_seconds") is None or abs(job["actual_duration_seconds"] - 3.0) > 0.35:
        failures.append(f"export: the session verified {job.get('actual_duration_seconds')} s")

source_check = subprocess.run(["sha256sum", "-c", str(out / "source.sha256")],
                              capture_output=True, text=True, check=False)
if source_check.returncode != 0:
    failures.append("the source file changed")

while_running = (out / "cancel-while-running.txt")
if while_running.exists() and not any(
        ".partial" in name for name in while_running.read_text(encoding="utf-8").split()):
    failures.append("cancel: no partial file existed while the stand-in FFmpeg ran")
left = sorted(p.name for p in (out / "cancel-exports").iterdir())
if left:
    failures.append(f"cancel: files left in the destination folder: {left}")
leftover = (out / "cancel-leftover-processes.txt")
if leftover.exists() and leftover.read_text(encoding="utf-8").strip():
    failures.append("cancel: the stand-in FFmpeg kept running after cancel")

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("clip export session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  for name in export cancel; do
    [[ -f "$OUT_DIR/$name.log" ]] && {
      echo "--- $name app log ---" >&2
      grep -E 'clip-export|panic|rror' "$OUT_DIR/$name.log" | tail -30 >&2
    }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"

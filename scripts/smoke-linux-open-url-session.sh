#!/usr/bin/env bash
# Open URL through the session's URL resolver, end to end (#993).
#
# Opens the real Open URL dialog with its keyboard shortcut and submits a YouTube link twice
# under a virtual display:
#   1. with no yt-dlp on PATH: the dialog's hint says it is missing and the link gets the
#      missing-tooling notice instead of reaching the engine;
#   2. with a yt-dlp on PATH: the hint says links open through it and the link is planned
#      for resolution and handed on.
# The app prints what the dialog showed, the session's plan for the submitted text and any
# notice on stderr (`OKP_DEBUG_INTERACTIONS`), so the check reads the real surface's answers.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-open-url-session-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session python3 realpath xdotool; do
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
mkdir -p "$OUT_DIR/no-tools" "$OUT_DIR/tools"
touch "$OUT_DIR/.okp-smoke-output"
# A stand-in resolver: the plan only needs it to exist and be executable.
printf '#!/bin/sh\nexit 1\n' >"$OUT_DIR/tools/yt-dlp"
chmod +x "$OUT_DIR/tools/yt-dlp"

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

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

app_pid=""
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

# Run the app with `path` as its whole PATH, open Open URL and submit a YouTube link.
submit() {
  local name="$1" path="$2"
  local log="$OUT_DIR/$name.log"
  local state="$OUT_DIR/$name-state"
  mkdir -p "$state/config/ok-player" "$state/state" "$state/cache"
  printf '%s\n' '{"version":2,"updates":{"auto_check":false}}' >"$state/config/ok-player/settings.json"
  env PATH="$path" XDG_CONFIG_HOME="$state/config" XDG_STATE_HOME="$state/state" \
    XDG_CACHE_HOME="$state/cache" "$BINARY" >"$log" 2>&1 &
  app_pid=$!
  local window_id=""
  for _ in $(seq 1 60); do
    window_id="$(xdotool search --name "OK Player" 2>/dev/null | head -n1 || true)"
    [[ -n "$window_id" ]] && break
    sleep 0.25
  done
  [[ -n "$window_id" ]] || { echo "no player window ($name)" >&2; return 1; }
  sleep 2
  xdotool windowfocus --sync "$window_id" 2>/dev/null || xdotool windowfocus "$window_id" || true
  xdotool key --clearmodifiers u
  for _ in $(seq 1 40); do
    grep -qF 'interaction: open-url-state=' "$log" 2>/dev/null && break
    sleep 0.25
  done
  sleep 1
  local dialog_id
  dialog_id="$(xdotool search --name "^Open URL$" 2>/dev/null | head -n1 || true)"
  if [[ -n "$dialog_id" ]]; then
    xdotool windowfocus --sync "$dialog_id" 2>/dev/null || xdotool windowfocus "$dialog_id" || true
  fi
  xdotool type --delay 15 'https://www.youtube.com/watch?v=fixture01'
  xdotool key --clearmodifiers Return
  for _ in $(seq 1 40); do
    grep -qF 'interaction: open-url-plan=' "$log" 2>/dev/null && break
    sleep 0.25
  done
  sleep 0.5
  stop_app
}

submit missing "$OUT_DIR/no-tools"
submit available "$OUT_DIR/tools:/usr/bin:/bin"
trap - EXIT

python3 - "$OUT_DIR" <<'PY'
import json
import sys
from pathlib import Path

out = Path(sys.argv[1])
URL = "https://www.youtube.com/watch?v=fixture01"


def read(name):
    state, plan, notice = None, None, None
    for line in (out / f"{name}.log").read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("interaction: open-url-state="):
            state = json.loads(line.split("=", 1)[1])
        elif line.startswith("interaction: open-url-plan="):
            plan = json.loads(line.split("=", 1)[1])
        elif line.startswith("interaction: open-url-notice="):
            notice = line.split("=", 1)[1]
    return state, plan, notice


failures = []
state, plan, notice = read("missing")
if not state or state["yt_dlp_available"] or "isn't installed" not in state["yt_dlp_hint"]:
    failures.append(f"without yt-dlp the dialog showed {state}")
if plan != {"tooling_missing": {"url": URL, "message": "YouTube and X links need yt-dlp — install it to open them."}}:
    failures.append(f"without yt-dlp the plan was {plan}")
if notice != "YouTube and X links need yt-dlp — install it to open them.":
    failures.append(f"without yt-dlp the notice was {notice!r}")

state, plan, notice = read("available")
if not state or not state["yt_dlp_available"] or state["yt_dlp_hint"] != "Web page links (YouTube, X and others) open via yt-dlp.":
    failures.append(f"with yt-dlp the dialog showed {state}")
if plan != {"play_resolved": {"url": URL}}:
    failures.append(f"with yt-dlp the plan was {plan}")
if notice is not None:
    failures.append(f"with yt-dlp a notice was shown: {notice!r}")

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("open url session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  for log in missing available; do
    [[ -f "$OUT_DIR/$log.log" ]] && { echo "--- $log log ---" >&2; grep -E 'open-url|panic|rror' "$OUT_DIR/$log.log" | tail -20 >&2; }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"

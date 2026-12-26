#!/usr/bin/env bash
# Replay cache through the session's coordinator, end to end (#993).
#
# Plays a direct loopback HTTP video in the real player twice under a virtual display:
#   1. with no yt-dlp on PATH: Settings' status says "yt-dlp is not installed" from the
#      start and nothing is saved;
#   2. with a yt-dlp on PATH: the status is "Ready for eligible public videos", the replay
#      downloads through that yt-dlp while the engine plays, and "Replay ready for History"
#      is shown once the copy is in the cache.
# The stand-in yt-dlp answers the VOD probe and fetches the clip from the loopback server.
# The app prints each status line and notice on stderr (`OKP_DEBUG_INTERACTIONS`).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_SMOKE_WAIT="$ROOT/scripts/smoke-wait.sh" # for the session below
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-replay-cache-session-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session ffmpeg python3 realpath; do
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
mkdir -p "$OUT_DIR/www" "$OUT_DIR/tools" "$OUT_DIR/no-tools"
touch "$OUT_DIR/.okp-smoke-output"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=320x180:r=24:d=20' \
  -f lavfi -i 'sine=frequency=440:duration=20' \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 -c:a aac -movflags +faststart \
  "$OUT_DIR/www/clip.mp4"

cat >"$OUT_DIR/tools/yt-dlp" <<'PY'
#!/usr/bin/env python3
import json, os, sys, urllib.request

args = sys.argv[1:]
url = args[-1]
if "--dump-single-json" in args:
    print(json.dumps({"_type": "video", "title": "Replay smoke", "duration": 20,
                      "is_live": False, "url": url}))
    raise SystemExit(0)
staging = args[args.index("--paths") + 1]
out = os.path.join(staging, "media.mp4")
with urllib.request.urlopen(url, timeout=20) as response, open(out, "wb") as handle:
    body = response.read()
    handle.write(body)
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "downloads.log"), "a") as log:
    log.write(url + "\n")
print("OKP-PROGRESS\t%d\t%d\t%d" % (len(body), len(body), len(body)), flush=True)
print("OKP-OUTPUT\t" + json.dumps(out), flush=True)
PY
chmod +x "$OUT_DIR/tools/yt-dlp"
# The app's whole PATH is one of these folders, so a yt-dlp installed on the host is never
# found; the stand-in still finds its interpreter.
ln -s "$(command -v python3)" "$OUT_DIR/tools/python3"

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
# These cases must discover the fixture (or no tool) on PATH, even after
# another session installed a managed copy. Open URL tests first-run installation.
export OKP_MANAGED_TOOLS=off
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_INTERACTIONS=1
export XDG_RUNTIME_DIR="$OUT_DIR/runtime"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"

server_pid=""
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
smoke_wait_server "$server_pid" "$OUT_DIR/http-port"
URL="http://127.0.0.1:$(cat "$OUT_DIR/http-port")/clip.mp4"
echo "$URL" >"$OUT_DIR/url"

# Play the clip with `path` as the app's whole PATH until `until` appears in its log, then
# `linger` seconds more.
play() {
  local name="$1" path="$2" until="$3" linger="$4"
  local log="$OUT_DIR/$name.log"
  local state="$OUT_DIR/$name-state"
  mkdir -p "$state/config/ok-player" "$state/state" "$state/cache"
  # CI runners have no sound card: the null audio output plays in real time without one.
  cat >"$state/config/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false },
  "advanced": { "mpv_conf": "ao=null\n" }
}
JSON
  env PATH="$path" XDG_CONFIG_HOME="$state/config" XDG_STATE_HOME="$state/state" XDG_DATA_HOME="$state/data" \
    XDG_CACHE_HOME="$state/cache" "$BINARY" "$URL" >"$log" 2>&1 &
  app_pid=$!
  # What the log has is judged below, also when this did not come.
  smoke_wait "$name: $until" "$app_pid" smoke_file_has "$log" "$until" || true
  sleep "$linger"
  stop_app
}

# Without yt-dlp the engine plays the clip for a while and nothing may be saved.
play missing "$OUT_DIR/no-tools" "interaction: replay-cache-status=yt-dlp is not installed" 6
play available "$OUT_DIR/tools" "interaction: replay-cache-notice=Replay ready for History" 0.5
trap - EXIT
cleanup

python3 - "$OUT_DIR" <<'PY'
import sys
from pathlib import Path

out = Path(sys.argv[1])
url = (out / "url").read_text().strip()


def lines(name, kind):
    prefix = f"interaction: replay-cache-{kind}="
    return [
        line[len(prefix):]
        for line in (out / f"{name}.log").read_text(encoding="utf-8", errors="replace").splitlines()
        if line.startswith(prefix)
    ]


def cached_files(name):
    files = out / f"{name}-state/cache/ok-player/replay-cache/files"
    return sorted(p.name for p in files.iterdir()) if files.is_dir() else []


failures = []
downloads_log = out / "tools/downloads.log"
downloads = downloads_log.read_text().splitlines() if downloads_log.exists() else []

statuses = lines("missing", "status")
if statuses[:1] != ["yt-dlp is not installed"] or set(statuses) != {"yt-dlp is not installed"}:
    failures.append(f"without yt-dlp the status lines were {statuses}")
if lines("missing", "notice"):
    failures.append(f"without yt-dlp notices were shown: {lines('missing', 'notice')}")
if cached_files("missing"):
    failures.append(f"without yt-dlp the cache holds {cached_files('missing')}")

statuses = lines("available", "status")
if statuses[:1] != ["Ready for eligible public videos"]:
    failures.append(f"with yt-dlp the first status was {statuses[:1]}")
if not any(status.startswith("Saving replay") for status in statuses):
    failures.append(f"with yt-dlp no download was shown: {statuses}")
if "Replay ready for History" not in statuses:
    failures.append(f"with yt-dlp the replay never became ready: {statuses}")
if lines("available", "notice") != ["Replay ready for History"]:
    failures.append(f"with yt-dlp the notices were {lines('available', 'notice')}")
if len(cached_files("available")) != 1:
    failures.append(f"with yt-dlp the cache holds {cached_files('available')}")
if downloads != [url]:
    failures.append(f"yt-dlp downloads were {downloads}, expected one of {url}")

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("replay cache session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  for log in missing available; do
    [[ -f "$OUT_DIR/$log.log" ]] && { echo "--- $log log ---" >&2; grep -E 'replay|Replay|panic|rror' "$OUT_DIR/$log.log" | tail -20 >&2; }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"

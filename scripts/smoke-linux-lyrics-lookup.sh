#!/usr/bin/env bash
# Online lyrics lookup (LRCLIB) on Linux, end to end, against a loopback fake LRCLIB (#993).
#
# The player's settings point `lyrics.lrclib_base_url` at a local HTTP server that answers
# like LRCLIB. Four runs, each a real audio file played by the real engine under a virtual
# display, each pressing the real button the lyrics surface shows:
#   1. "Midnight Echo": no sidecar, so the session offers Look up online. Pressing it fetches
#      the synced sheet from the fake LRCLIB (`/api/get`), the surface renders it with the
#      LRCLIB origin, and the highlight walks the lines as the engine plays.
#   2. "Midnight Echo" again, a new process: the sheet comes from the cache the first lookup
#      wrote, with no request to LRCLIB at all.
#   3. "Unknown Song": the lookup finds nothing (`/api/get` 404, `/api/search` empty); the
#      surface shows the session's not-found state and the button reads Try again.
#   4. "Slow Signal": the server holds the answer; the surface shows the lookup running with
#      Cancel, and pressing it returns to the cancelled state at once.
# No lookup happens without the button: the server must see exactly one `/api/get` per
# pressed lookup, every one with the OK Player User-Agent.
# The app prints every rendered view as JSON, every button it shows and every press on
# stderr (`OKP_DEBUG_INTERACTIONS`), and the geometry of the button it renders.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-lyrics-lookup-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"
source "$ROOT/scripts/smoke-wait.sh"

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
mkdir -p "$OUT_DIR/music"
touch "$OUT_DIR/.okp-smoke-output"

make_track() {
  local file="$1" title="$2"
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i 'sine=frequency=440:duration=600' \
    -metadata title="$title" -metadata artist="Fixture Band" -metadata album="Lookup Sessions" \
    -c:a flac "$OUT_DIR/music/$file.flac"
}
make_track Echo "Midnight Echo"
make_track Unknown "Unknown Song"
make_track Slow "Slow Signal"

# The fake LRCLIB: answers on 127.0.0.1, logs every request, holds "Slow Signal" until told.
cat >"$OUT_DIR/fake-lrclib.py" <<'PY'
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

out_dir = sys.argv[1]
release = threading.Event()
log_lock = threading.Lock()
SHEET = "".join([
    "[00:00.00]Echoes across the midnight sky\n",
    "[00:02.50]Silver rails go rushing by\n",
    "[00:05.00]Headlights paint the quiet lane\n",
    "[00:07.50]Soft reflections in the rain\n",
    "[00:10.00]Every signal finds its home\n",
    # The sheet comes whenever the lookup is over, and there is always a next line to walk to.
    *(f"[{s // 60:02d}:{s % 60:02d}.00]And on it goes\n" for s in range(15, 600, 5)),
])


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_json(self, status, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        parsed = urlsplit(self.path)
        if parsed.path == "/control/release":
            release.set()
            self.send_response(204)
            self.end_headers()
            return
        params = {key: values[0] for key, values in parse_qs(parsed.query).items()}
        with log_lock, open(f"{out_dir}/lrclib-requests.jsonl", "a", encoding="utf-8") as log:
            log.write(json.dumps({
                "path": parsed.path,
                "query": params,
                "user_agent": self.headers.get("User-Agent", ""),
                "at_ms": time.time_ns() // 1_000_000,
            }) + "\n")
        track = params.get("track_name", "")
        duration = float(params.get("duration", "20") or 20)
        if parsed.path == "/api/get":
            if track == "Midnight Echo":
                self.send_json(200, {
                    "trackName": "Midnight Echo", "artistName": "Fixture Band",
                    "albumName": "Lookup Sessions", "duration": duration,
                    "instrumental": False, "syncedLyrics": SHEET,
                    "plainLyrics": "Echoes across the midnight sky\n",
                })
                return
            if track == "Slow Signal":
                release.wait()
                self.send_json(200, {
                    "trackName": "Slow Signal", "artistName": "Fixture Band",
                    "albumName": "Lookup Sessions", "duration": duration,
                    "instrumental": False, "syncedLyrics": "[00:01.00]A late answer\n",
                })
                return
            self.send_json(404, {"code": 404, "name": "TrackNotFound"})
            return
        if parsed.path == "/api/search":
            self.send_json(200, [])
            return
        self.send_json(404, {"code": 404, "name": "NotFound"})


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(f"{out_dir}/lrclib-port", "w", encoding="utf-8") as stream:
    stream.write(str(server.server_port))
server.serve_forever(poll_interval=0.05)
PY
: >"$OUT_DIR/lrclib-requests.jsonl"
python3 "$OUT_DIR/fake-lrclib.py" "$OUT_DIR" 2>"$OUT_DIR/fake-lrclib.log" &
server_pid=$!
stop_server() {
  kill "$server_pid" 2>/dev/null || true
  wait "$server_pid" 2>/dev/null || true
}
trap stop_server EXIT
smoke_wait_server "$server_pid" "$OUT_DIR/lrclib-port" || {
  echo "the fake LRCLIB did not start" >&2
  tail -20 "$OUT_DIR/fake-lrclib.log" >&2
  exit 1
}
LRCLIB_URL="http://127.0.0.1:$(cat "$OUT_DIR/lrclib-port")"

if ! env xvfb-run -a --server-args='-screen 0 1280x900x24 -extension GLX -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" "$LRCLIB_URL" "$ROOT/scripts/smoke-wait.sh" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
LRCLIB_URL="$3"
source "$4"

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
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
# CI runners have no sound card: the null audio output plays in real time without one.
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<JSON
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false },
  "advanced": { "mpv_conf": "ao=null\n" },
  "lyrics": { "lrclib_base_url": "$LRCLIB_URL" }
}
JSON

fail() {
  printf '%s\n' "$1" >>"$OUT_DIR/failures.txt"
  echo "FAIL: $1" >&2
}
: >"$OUT_DIR/failures.txt"

app_pid=""
stop_app() {
  [[ -n "$app_pid" ]] || return 0
  kill -TERM "$app_pid" 2>/dev/null || true
  for _ in $(seq 1 100); do
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -KILL "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
}
trap stop_app EXIT

start() {
  local name="$1"
  "$BINARY" "$OUT_DIR/music/$name.flac" >"$OUT_DIR/$2.log" 2>&1 &
  app_pid=$!
}

# Whether a line of `log` holds every given needle.
has_line() {
  python3 - "$@" <<'PY'
import sys
log, needles = sys.argv[1], sys.argv[2:]
try:
    lines = open(log, encoding="utf-8", errors="replace").read().splitlines()
except FileNotFoundError:
    raise SystemExit(1)
raise SystemExit(0 if any(all(n in line for n in needles) for line in lines) else 1)
PY
}

# Wait until it does; 1 when it never comes.
wait_for() {
  local log="$1"
  shift
  smoke_wait "$(basename "$log"): $*" "$app_pid" has_line "$log" "$@"
}

# Whether the highlight went through three lines one after another, each about when the sheet has it.
# In a player whose highlight does not follow the sound no three lines do.
walks() {
  python3 - "$1" <<'PY'
import sys
walked = []
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    at, _, said = line.strip().partition(" ")
    walked.append((int(at), int(said.split("=", 1)[1])))
sheet = lambda n: n * 2500 if n <= 4 else 10000 + (n - 4) * 5000


def follows(a, b):
    return b[1] == a[1] + 1 and abs((b[0] - a[0]) - (sheet(b[1]) - sheet(a[1]))) <= 2000


raise SystemExit(0 if any(follows(a, b) and follows(b, c)
                          for a, b, c in zip(walked, walked[1:], walked[2:])) else 1)
PY
}

# When the server got the question about "Slow Signal", in ms; 1 when it has none.
slow_asked_at() {
  python3 - "$OUT_DIR/lrclib-requests.jsonl" <<'PY'
import json
import sys
for line in open(sys.argv[1], encoding="utf-8"):
    request = json.loads(line)
    if request["query"].get("track_name") == "Slow Signal":
        print(request["at_ms"])
        raise SystemExit(0)
raise SystemExit(1)
PY
}

# Press the lyrics surface's action button: its centre, from the latest geometry the
# app published for it, in window coordinates.
press_action() {
  local log="$1" point window_id=""
  point="$(python3 - "$log" <<'PY'
import sys
latest = None
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    if " part=lyrics-action-0 " not in line:
        continue
    fields = dict(item.split("=", 1) for item in line.split() if "=" in item)
    try:
        x, y = float(fields["local-x"]), float(fields["local-y"])
        w, h = float(fields["w"]), float(fields["h"])
    except (KeyError, ValueError):
        continue
    if w > 0 and h > 0:
        latest = (round(x + w / 2), round(y + h / 2))
if latest is None:
    raise SystemExit(1)
print(*latest)
PY
)" || return 1
  for _ in $(seq 1 50); do
    window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
    [[ -n "$window_id" ]] && break
    sleep 0.1
  done
  [[ -n "$window_id" ]] || return 1
  xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
  # shellcheck disable=SC2086
  xdotool mousemove --window "$window_id" $point click 1
}

# Press until the app reports the press (a press can land before the button is mapped).
press_until() {
  local log="$1" action="$2"
  local started=$SECONDS
  while ((SECONDS - started < 30)); do
    press_action "$log" || true
    # A press that is only slow must not be followed by one on the next button.
    within 5 wait_for "$log" "interaction: lyrics-action=$action" 2>/dev/null && return 0
    kill -0 "$app_pid" 2>/dev/null || break
  done
  echo "this was never pressed: $action" >&2
  return 1
}

# 1. Look up online fetches the synced sheet from LRCLIB.
start Echo echo-lookup
smoke_stamp "$app_pid" "$OUT_DIR/echo-lookup.log" 'interaction: lyrics-active=' "$OUT_DIR/echo-lookup.times"
if ! wait_for "$OUT_DIR/echo-lookup.log" 'interaction: lyrics-view=' '"state":"missing"' '"can_lookup_online":true'; then
  fail "Midnight Echo: the session never offered an online lookup"
elif ! within 10 wait_for "$OUT_DIR/echo-lookup.log" 'interaction: lyrics-action-button=Look up online'; then
  fail "Midnight Echo: the surface never showed Look up online"
elif ! press_until "$OUT_DIR/echo-lookup.log" lookup; then
  fail "Midnight Echo: pressing Look up online reached no lookup"
elif ! within 20 wait_for "$OUT_DIR/echo-lookup.log" 'interaction: lyrics-view=' '"state":"synced"' '"origin":"lrclib_exact"'; then
  fail "Midnight Echo: the fetched synced sheet never rendered"
elif ! smoke_wait "echo-lookup.log: three lines in a row" "$app_pid" walks "$OUT_DIR/echo-lookup.times"; then
  fail "Midnight Echo: the highlight did not walk the fetched sheet"
fi
stop_app

# 2. The second open reads the cache the lookup wrote, without LRCLIB.
start Echo echo-cached
if ! wait_for "$OUT_DIR/echo-cached.log" 'interaction: lyrics-view=' '"state":"synced"' '"origin":"cache"'; then
  fail "Midnight Echo reopened: the cached sheet never rendered"
fi
stop_app

# 3. A lookup that finds nothing says so and offers Try again.
start Unknown unknown
if ! wait_for "$OUT_DIR/unknown.log" 'interaction: lyrics-action-button=Look up online'; then
  fail "Unknown Song: the surface never showed Look up online"
elif ! press_until "$OUT_DIR/unknown.log" lookup; then
  fail "Unknown Song: pressing Look up online reached no lookup"
elif ! within 20 wait_for "$OUT_DIR/unknown.log" 'interaction: lyrics-view=' '"state":"not_found"' '"message":"No lyrics found on LRCLIB"'; then
  fail "Unknown Song: the not-found state never rendered"
elif ! within 10 wait_for "$OUT_DIR/unknown.log" 'interaction: lyrics-action-button=Try again'; then
  fail "Unknown Song: the surface did not offer Try again"
fi
stop_app

# 4. A lookup in flight shows Cancel, and Cancel ends it at once.
start Slow slow
if ! wait_for "$OUT_DIR/slow.log" 'interaction: lyrics-action-button=Look up online'; then
  fail "Slow Signal: the surface never showed Look up online"
elif ! press_until "$OUT_DIR/slow.log" lookup; then
  fail "Slow Signal: pressing Look up online reached no lookup"
elif ! within 10 smoke_wait "the question about Slow Signal" "$app_pid" slow_asked_at >/dev/null; then
  fail "Slow Signal: the lookup never asked LRCLIB"
elif ! within 10 wait_for "$OUT_DIR/slow.log" 'interaction: lyrics-view=' '"state":"loading"' '"lookup_in_flight":true'; then
  fail "Slow Signal: the running lookup never rendered"
elif ! within 10 wait_for "$OUT_DIR/slow.log" 'interaction: lyrics-action-button=Cancel'; then
  fail "Slow Signal: the surface did not offer Cancel while the lookup ran"
elif ! press_until "$OUT_DIR/slow.log" cancel; then
  fail "Slow Signal: pressing Cancel reached nothing"
elif ! within 5 wait_for "$OUT_DIR/slow.log" 'interaction: lyrics-view=' '"state":"missing"' '"message":"Lyrics lookup cancelled"'; then
  fail "Slow Signal: Cancel did not return to the cancelled state"
else
  # The player gives a lookup up by itself after 12 s. Only before that it was Cancel.
  lookup_ms=$(($(smoke_now_ms) - $(slow_asked_at)))
  echo "slow_lookup_cancelled_after_ms=$lookup_ms"
  ((lookup_ms < 11500)) ||
    fail "Slow Signal: cancelled $lookup_ms ms after the lookup began, which could be its own end"
fi
python3 -c "import sys, urllib.request; urllib.request.urlopen(sys.argv[1] + '/control/release', timeout=5)" "$LRCLIB_URL" || true
stop_app
trap - EXIT
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  exit 1
fi

failed=0
python3 - "$OUT_DIR" <<'PY' || failed=1
import json
import sys
from pathlib import Path

out = Path(sys.argv[1])
failures = [line for line in (out / "failures.txt").read_text().splitlines() if line]
requests = [json.loads(line) for line in (out / "lrclib-requests.jsonl").read_text().splitlines() if line]
gets = [r for r in requests if r["path"] == "/api/get"]
by_track = {}
for request in gets:
    by_track.setdefault(request["query"].get("track_name"), []).append(request)
# One press, one exact lookup: the cached reopen asks nothing, and nothing asks unprompted.
expected = {"Midnight Echo": 1, "Unknown Song": 1, "Slow Signal": 1}
counts = {track: len(by_track.get(track, [])) for track in expected}
if counts != expected or set(by_track) - set(expected):
    failures.append(f"LRCLIB /api/get requests per track: {counts}, all: {sorted(by_track)}")
searches = [r["query"].get("track_name") for r in requests if r["path"] == "/api/search"]
if searches != ["Unknown Song"]:
    failures.append(f"LRCLIB /api/search requests: {searches}")
for request in requests:
    if not request["user_agent"].startswith("OK Player/"):
        failures.append(f"a request without the OK Player User-Agent: {request}")
echo = next((r for r in gets if r["query"].get("track_name") == "Midnight Echo"), None)
if echo and (echo["query"].get("artist_name") != "Fixture Band" or not echo["query"].get("duration")):
    failures.append(f"Midnight Echo was not looked up by its tags and duration: {echo['query']}")

print(f"lrclib requests: {[(r['path'], r['query'].get('track_name')) for r in requests]}")
if failures:
    print("--- failures ---", file=sys.stderr)
    for failure in failures:
        print(failure, file=sys.stderr)
    raise SystemExit(1)
print("lyrics lookup smoke: pass")
PY
if ((failed)); then
  # What the waits of the session said, so that the reason is here and not only in its log.
  grep -E 'never came|ended before|never pressed' "$OUT_DIR/session.log" >&2 || true
  exit 1
fi

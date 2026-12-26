#!/usr/bin/env bash
# Open URL through the session's URL resolver, end to end (#993).
#
# Submits a YouTube URL without yt-dlp and plays a generic web page with a
# fixture resolver. Verify the canonical URL owns the only History row and its page thumbnail.
# A fresh profile without yt-dlp on PATH installs the player's own copy from a local release
# folder and resolves the page through it (#1230); the other cases keep the copy off.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-open-url-session-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session python3 realpath xdotool ffmpeg ffprobe; do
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
mkdir -p "$OUT_DIR/no-tools" "$OUT_DIR/tools" "$OUT_DIR/www" "$OUT_DIR/release"
touch "$OUT_DIR/.okp-smoke-output"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=320x180:r=24:d=20' \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -movflags +faststart \
  "$OUT_DIR/www/clip.mp4"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'color=magenta:s=96x54' -frames:v 1 "$OUT_DIR/www/poster.png"
cat >"$OUT_DIR/tools/yt-dlp" <<'PYTHON'
#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

out = Path(os.environ["OKP_URL_FIXTURE"])
if sys.argv[1:] == ["--version"]:
    print("2026.12.15")
    raise SystemExit(0)
assert "--dump-single-json" in sys.argv, sys.argv
assert sys.argv[-1] == "https://example.test/watch/fixture", sys.argv
with (out / "resolver.log").open("a") as log:
    log.write(sys.argv[-1] + "\n")
port = (out / "port").read_text().strip()
print(json.dumps({"_type": "video", "title": "Resolved fixture", "duration": 20,
                  "url": f"http://127.0.0.1:{port}/clip.mp4",
                  "thumbnail": f"http://127.0.0.1:{port}/poster.png"}))
PYTHON
chmod +x "$OUT_DIR/tools/yt-dlp"
# The same fixture as a release of the player's own copy, named and packed as
# the official release ships it: the unpacked ("onedir") build in a zip.
case "$(uname -m)" in
  x86_64) release_entry=yt-dlp_linux ;;
  aarch64) release_entry=yt-dlp_linux_aarch64 ;;
  *) echo "No yt-dlp release for $(uname -m)" >&2; exit 2 ;;
esac
release_asset="$release_entry.zip"
python3 - "$OUT_DIR/tools/yt-dlp" "$OUT_DIR/release/$release_asset" "$release_entry" <<'PYTHON'
import sys
import zipfile

source, target, entry = sys.argv[1:4]
info = zipfile.ZipInfo(entry)
info.external_attr = 0o100755 << 16
with open(source, "rb") as script, zipfile.ZipFile(target, "w") as archive:
    archive.writestr(info, script.read())
PYTHON
(cd "$OUT_DIR/release" && sha256sum "$release_asset" >SHA2-256SUMS)

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" "$ROOT/scripts/smoke-wait.sh" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
source "$3"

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
export OKP_DEBUG_PLAYLIST_SMOKE=1
export OKP_URL_FIXTURE="$OUT_DIR"
export OKP_MANAGED_TOOLS=off
export XDG_RUNTIME_DIR="$OUT_DIR/runtime"
mkdir -m 0700 "$XDG_RUNTIME_DIR"

python3 - "$OUT_DIR" <<'SERVER' &
import http.server, os, sys
from pathlib import Path

out = Path(sys.argv[1])
os.chdir(out / "www")
with http.server.ThreadingHTTPServer(("127.0.0.1", 0), http.server.SimpleHTTPRequestHandler) as server:
    (out / "port").write_text(str(server.server_port))
    server.serve_forever()
SERVER
server_pid=$!
smoke_wait_server "$server_pid" "$OUT_DIR/port"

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
trap 'stop_app; kill "$server_pid" 2>/dev/null || true' EXIT

window_named() {
  xdotool search --onlyvisible --name "$1" >/dev/null 2>&1
}

# Home takes keys: the last word about its place is that the pointer finds it.
home_is_up() {
  grep -F 'interaction: geometry part=welcome ' "$1" 2>/dev/null | tail -n1 | grep -q ' interactive=1'
}

one_poster() {
  local posters
  posters="$(compgen -G "$1/cache/ok-player/continue-watching-posters/*.jpg")" || return 1
  [[ "$(wc -l <<<"$posters")" == 1 && -s "$posters" ]]
}

# Run the app with `path` as its whole PATH and submit through the Open URL dialog.
submit() {
  local name="$1" path="$2" url="$3"
  local log="$OUT_DIR/$name.log"
  local state="$OUT_DIR/${4:-$name}-state"
  mkdir -p "$state/config/ok-player" "$state/state" "$state/cache" "$state/home" "$state/data"
  printf '%s\n' '{"version":2,"updates":{"auto_check":false},"online_video":{"replay_cache_enabled":false}}' >"$state/config/ok-player/settings.json"
  env "${CASE_ENV[@]}" PATH="$path" XDG_CONFIG_HOME="$state/config" XDG_STATE_HOME="$state/state" \
    XDG_CACHE_HOME="$state/cache" XDG_DATA_HOME="$state/data" HOME="$state/home" "$BINARY" >"$log" 2>&1 &
  app_pid=$!
  local window_id=""
  smoke_wait "$name: the player's window" "$app_pid" window_named "OK Player" || return 1
  window_id="$(xdotool search --onlyvisible --name "OK Player" | head -n1)"
  smoke_wait "$name: Home" "$app_pid" home_is_up "$log" || return 1
  # Home is drawn a moment before the window takes keys, and nothing says when it does. So the key is
  # pressed again when no dialog came, and said how often.
  local press
  for press in 1 2 3; do
    xdotool windowfocus --sync "$window_id" 2>/dev/null || xdotool windowfocus "$window_id" || true
    xdotool key --clearmodifiers u
    within 5 smoke_wait "$name: the Open URL dialog" "$app_pid" \
      smoke_file_has "$log" 'interaction: open-url-state=' && break
    ((press < 3)) || return 1
  done
  echo "$name: key_presses=$press"
  within 10 smoke_wait "$name: the window of the dialog" "$app_pid" window_named '^Open URL$' || return 1
  local dialog_id
  dialog_id="$(xdotool search --onlyvisible --name "^Open URL$" | head -n1)"
  xdotool windowfocus --sync "$dialog_id" 2>/dev/null || xdotool windowfocus "$dialog_id" || true
  sleep 1 # its address field takes the focus in the frame after that, and says so nowhere
  xdotool key --clearmodifiers ctrl+a # a second press that came late has written there
  xdotool type --delay 15 "$url"
  xdotool key --clearmodifiers Return
  within 10 smoke_wait "$name: what the dialog does with the address" "$app_pid" \
    smoke_file_has "$log" 'interaction: open-url-plan=' || return 1
  if [[ "$name" != missing ]]; then
    # The player answers the viewer here. One that gets its own yt-dlp first has more to do.
    local answer=10
    [[ "$name" != managed ]] || answer=30
    within "$answer" smoke_wait "$name: the resolved page is loaded" "$app_pid" \
      smoke_file_has "$log" 'playlist-smoke: file-loaded' || return 1
    within 10 smoke_wait "$name: one URL poster" "$app_pid" one_poster "$state" || return 1
    local posters=("$state/cache/ok-player/continue-watching-posters/"*.jpg)
    [[ "${#posters[@]}" == 1 && -s "${posters[0]}" ]] ||
      { echo "Expected one URL poster" >&2; return 1; }
    [[ "$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height \
      -of csv=s=x:p=0 "${posters[0]}")" == "96x54" ]] ||
      { echo "Expected the page thumbnail as the URL poster" >&2; return 1; }
  fi
  stop_app
}

CASE_ENV=()
submit missing "$OUT_DIR/no-tools" 'https://www.youtube.com/watch?v=fixture01'
submit available "$OUT_DIR/tools:/usr/bin:/bin" 'https://example.test/watch/fixture?t=4'
submit reopened "$OUT_DIR/tools:/usr/bin:/bin" 'https://example.test/watch/fixture#t=6' available
CASE_ENV=(OKP_MANAGED_TOOLS=on "OKP_MANAGED_TOOLS_SOURCE=$OUT_DIR/release")
submit managed "$OUT_DIR/no-tools:/usr/bin:/bin" 'https://example.test/watch/fixture?t=8'

python3 - "$OUT_DIR" <<'PY'
import json
import os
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
PAGE = "https://example.test/watch/fixture"
if plan != {"play_resolved": {"url": f"{PAGE}?t=4"}}:
    failures.append(f"with yt-dlp the plan was {plan}")
if notice is not None:
    failures.append(f"with yt-dlp a notice was shown: {notice!r}")

state, plan, notice = read("managed")
hints = {"Web page links (YouTube, X and others) open via yt-dlp.",
         "Web page links (YouTube, X and others) open via yt-dlp, which the player is downloading now."}
if not state or not state["yt_dlp_available"] or state["yt_dlp_hint"] not in hints:
    failures.append(f"with the player's own yt-dlp the dialog showed {state}")
if plan != {"play_resolved": {"url": f"{PAGE}?t=8"}}:
    failures.append(f"with the player's own yt-dlp the plan was {plan}")
if notice is not None:
    failures.append(f"with the player's own yt-dlp a notice was shown: {notice!r}")
release_entry = "yt-dlp_linux_aarch64" if os.uname().machine == "aarch64" else "yt-dlp_linux"
managed = out / "managed-state/data/ok-player/tools/yt-dlp/current" / release_entry
if not managed.is_file() or managed.read_bytes() != (out / "tools/yt-dlp").read_bytes():
    failures.append(f"the player's own yt-dlp was not installed at {managed}")

calls = (out / "resolver.log").read_text().splitlines()
if calls != [PAGE, PAGE, PAGE]:
    failures.append(f"expected every session resolution to use the canonical page, got {calls}")
history = json.loads((out / "available-state/state/ok-player/history.json").read_text())
entries = history["files"]
if list(entries) != [PAGE] or entries[PAGE].get("title") != "Resolved fixture":
    failures.append(f"expected one URL entry with the resolved title, got {entries}")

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
  for log in missing available reopened managed; do
    [[ -f "$OUT_DIR/$log.log" ]] && { echo "--- $log log ---" >&2; grep -E 'open-url|panic|rror|focus target|load-step|part=welcome|keyboard=' "$OUT_DIR/$log.log" | tail -20 >&2; }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"

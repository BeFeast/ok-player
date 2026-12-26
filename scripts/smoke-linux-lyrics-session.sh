#!/usr/bin/env bash
# Lyrics through the session's lyrics coordinator, end to end (#993).
#
# Plays three real audio files under a virtual display:
#   1. one with a synced `.lrc` sidecar: the surface renders the session's synced view and
#      the highlight walks the lines in order as the real engine plays;
#   2. one with a plain (untimed) sidecar: the session's plain view, no active line;
#   3. one without a sidecar: the session's honest empty-state message;
#   4. a synced track in a folder whose name is not valid UTF-8 (#1052): the session
#      finds the sidecar next to the exact file the app plays.
# The app prints every rendered sheet as the session view's JSON and every highlight move
# on stderr (`OKP_DEBUG_INTERACTIONS`), so the check reads what the surface rendered.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-lyrics-session-smoke}"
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
mkdir -p "$OUT_DIR"
touch "$OUT_DIR/.okp-smoke-output"
mkdir -p "$OUT_DIR/music"

for name in Synced Plain Missing; do
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i 'sine=frequency=440:duration=60' \
    -metadata title="$name Song" -metadata artist="Smoke Band" \
    -c:a flac "$OUT_DIR/music/$name.flac"
done
# A line every 2.5 s to the end of the song: a player that is busy for a moment follows again after it.
python3 - >"$OUT_DIR/music/Synced.lrc" <<'LRC'
first = ["First line at the start", "Second line", "Third line"]
for number in range(24):
    print(f"[00:{number * 2.5:05.2f}]{first[number] if number < 3 else f'Line {number + 1}'}")
LRC
printf 'Untimed one\nUntimed two\n' >"$OUT_DIR/music/Plain.lrc"
# Latin-1 "café": the byte 0xE9 alone is not valid UTF-8.
ODD_DIR="$OUT_DIR/music/caf"$'\xe9'
mkdir -p "$ODD_DIR"
cp "$OUT_DIR/music/Synced.flac" "$ODD_DIR/Odd.flac"
printf '[00:00.00]Found beside the exact file\n[00:02.50]Still here\n' >"$ODD_DIR/Odd.lrc"

if ! env xvfb-run -a --server-args='-screen 0 1280x900x24 -extension GLX -nolisten tcp' \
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
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
# CI runners have no sound card: the null audio output plays in real time without one.
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false },
  "advanced": { "mpv_conf": "ao=null\n" }
}
JSON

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

# Play one file and wait until the log holds a line containing `needle`.
play() {
  play_file "$1" "$OUT_DIR/music/$1.flac" "$2"
}

# Whether the highlight went through three lines in a row: each about as long after the one before as
# in the sheet, and none more than 5 s behind the sound. Nor ahead of it: the sound cannot be further
# than the time since the player was started, which a busy machine only makes longer. Says how late the
# third was, in ms.
walks() {
  python3 - "$1" "$OUT_DIR/music/Synced.lrc" "$launched_at" <<'PY'
import sys
sheet = [round(1000 * (60 * int(line[1:3]) + float(line[4:9]))) for line in open(sys.argv[2])]
launched, start, walked = int(sys.argv[3]), None, []
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    at, _, said = line.strip().partition(" ")
    if said.startswith("interaction: load-step=playing") and start is None:
        start = int(at)
    elif said.startswith("interaction: lyrics-active="):
        walked.append((int(at), int(said.split("=", 1)[1])))


def follows(a, b):
    return b[1] == a[1] + 1 and abs((b[0] - a[0]) - (sheet[b[1]] - sheet[a[1]])) <= 1500


for a, b, c in zip(walked, walked[1:], walked[2:]):
    if c[0] - launched < sheet[c[1]]:
        continue
    if start is not None and follows(a, b) and follows(b, c) and c[0] - start - sheet[c[1]] <= 5000:
        print(f"line_behind_sound_ms={c[0] - start - sheet[c[1]]}")
        raise SystemExit(0)
raise SystemExit(1)
PY
}

play_file() {
  local name="$1" file="$2" needle="$3"
  launched_at="$(smoke_now_ms)"
  "$BINARY" "$file" >"$OUT_DIR/$name.log" 2>&1 &
  app_pid=$!
  smoke_stamp "$app_pid" "$OUT_DIR/$name.log" 'interaction: l' "$OUT_DIR/$name.times"
  # What the log has is judged below, also when this did not come.
  if [[ "$needle" == walks ]]; then
    smoke_wait "$name: three lines in a row, each with its sound" "$app_pid" walks "$OUT_DIR/$name.times" || true
  else
    smoke_wait "$name: $needle" "$app_pid" smoke_file_has "$OUT_DIR/$name.log" "$needle" || true
  fi
  sleep 0.5
  stop_app
}

play Synced walks
walks "$OUT_DIR/Synced.times" >"$OUT_DIR/walks.txt" || true
cat "$OUT_DIR/walks.txt"
play Plain '"state":"plain"'
play Missing '"state":"missing"'
play_file NonUtf8 "$OUT_DIR/music/caf"$'\xe9'"/Odd.flac" '"state":"synced"'
trap - EXIT

python3 - "$OUT_DIR" <<'PY'
import json
import os
import sys
from pathlib import Path

out = Path(sys.argv[1])


def read(name):
    views, active = [], []
    for line in (out / f"{name}.log").read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("interaction: lyrics-view="):
            views.append(json.loads(line.split("=", 1)[1]))
        elif line.startswith("interaction: lyrics-active="):
            active.append(int(line.split("=", 1)[1]))
    return views, active


failures = []
views, active = read("Synced")
synced = [view for view in views if view["state"] == "synced"]
if not synced:
    failures.append(f"the synced sheet never rendered: {[view['state'] for view in views]}")
else:
    view = synced[0]
    texts = [line["text"] for line in view["lines"]]
    if len(texts) != 24 or texts[:3] != ["First line at the start", "Second line", "Third line"]:
        failures.append(f"synced lines: {texts}")
    if view["header"] != "LYRICS" or not view["source"]["location"].endswith("/Synced.flac"):
        failures.append(f"synced header/source: {view['header']!r} {view['source']}")
    if not (out / "walks.txt").read_text():
        times = (out / "Synced.times").read_text(encoding="utf-8", errors="replace").splitlines()
        times = [line for line in times if "lyrics-active=" in line or "load-step=playing" in line]
        failures.append(f"the highlight never followed the sound for three lines in a row: {times}")
if any(view["state"] not in ("loading", "synced") for view in views):
    failures.append(f"unexpected states for the synced file: {[view['state'] for view in views]}")

views, active = read("Plain")
plain = [view for view in views if view["state"] == "plain"]
if not plain:
    failures.append("the plain sheet never rendered")
else:
    view = plain[0]
    if [line["text"] for line in view["lines"]] != ["Untimed one", "Untimed two"]:
        failures.append(f"plain lines: {view['lines']}")
    if view["header"] != "LYRICS · NOT SYNCED":
        failures.append(f"plain header: {view['header']!r}")
    if active:
        failures.append(f"a plain sheet got an active line: {active}")

views, _ = read("Missing")
missing = [view for view in views if view["state"] == "missing"]
if not missing:
    failures.append("the missing-sheet state never rendered")
elif missing[0]["message"] != "No lyrics found for this track" or missing[0]["lines"]:
    failures.append(f"missing state: {missing[0]}")

views, _ = read("NonUtf8")
synced = [view for view in views if view["state"] == "synced"]
expected = list(os.fsencode(str(out)) + b"/music/caf\xe9/Odd.flac")
if not synced:
    failures.append(f"non-UTF-8 path: the sidecar was not found: {[view['state'] for view in views]}")
else:
    view = synced[0]
    if [line["text"] for line in view["lines"]] != ["Found beside the exact file", "Still here"]:
        failures.append(f"non-UTF-8 path lines: {view['lines']}")
    if view["source"].get("path_bytes") != expected:
        failures.append(f"non-UTF-8 path source: {view['source']}")

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("lyrics session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  for log in Synced Plain Missing NonUtf8; do
    [[ -f "$OUT_DIR/$log.log" ]] && { echo "--- $log log ---" >&2; grep -E 'interaction: lyrics|panic|rror' "$OUT_DIR/$log.log" | tail -20 >&2; }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"

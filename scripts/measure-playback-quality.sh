#!/usr/bin/env bash
# Measure the frames and the sound of a player that is already playing the quality clip, and
# have playback-quality.py judge them. smoke-linux-appimage.sh calls it in its own session:
#
#   OKP_SMOKE_QUALITY=software|hardware OKP_PRESENT_LOG=... measure-playback-quality.sh <evidence-dir>
#
# OKP_SMOKE_CONTROL=muted or stalled spoils the playback first. "control: ..." is printed only
# once the sound server says the player is muted, or the kernel says that it is stopped.
#
# Exit 0: no defect. Exit 1: defects, named in the last line "Playback quality (...) FAILED: ...".
# Exit 3: the measurement itself failed, "Could not measure playback quality: ...". It is a script
# and not a function because "set -e" does nothing in a function whose status is tested.
set -euo pipefail

evidence="${1:?usage: measure-playback-quality.sh <evidence-dir>}"
quality="${OKP_SMOKE_QUALITY:?}"
control="${OKP_SMOKE_CONTROL:-}"
judge="$(dirname "$(realpath "$0")")/playback-quality.py"
report="$evidence/quality.txt"
capture="$evidence/audio-s16le-48000-stereo.raw"
seconds=8
player='' recorder='' reason='' concluded=''

finish() {
  local status=$?
  if [[ -n "$recorder" ]]; then kill "$recorder" 2>/dev/null || true; fi
  if [[ -n "$player" ]]; then kill -CONT "$player" 2>/dev/null || true; fi
  if [[ -z "$concluded" ]]; then
    echo "Could not measure playback quality: ${reason:-a command failed with status $status}"
    exit 3
  fi
}
trap finish EXIT

give_up() {
  reason="$*"
  exit 3
}

monotonic_ns() {
  python3 -c 'import time; print(time.monotonic_ns())'
}

# Fields of /proc/PID/stat after the name, which may itself have spaces and brackets.
player_stat() {
  local line
  line="$(cat "/proc/$player/stat")" || return 1
  echo "${line##*) }"
}

cpu_ticks() {
  local -a fields
  read -r -a fields <<<"$(player_stat)"
  [[ "${fields[11]:-}" =~ ^[0-9]+$ && "${fields[12]:-}" =~ ^[0-9]+$ ]] || return 1
  echo $(( fields[11] + fields[12] ))
}

mute() {
  local stream streams
  streams="$(pactl list short sink-inputs | cut -f1)"
  [[ -n "$streams" ]] || give_up "the player has no stream to mute"
  for stream in $streams; do pactl set-sink-input-mute "$stream" 1; done
  pactl --format=json list sink-inputs | jq -e 'length > 0 and all(.[]; .mute)' >/dev/null ||
    give_up "the sound server did not mute the player"
  echo "control: the sound server confirms that the player is muted"
}

stall() {
  local state=''
  kill -STOP "$player"
  for (( attempt=1; attempt<=20; attempt++ )); do
    state="$(player_stat)"
    if [[ "$state" == T* ]]; then break; fi
    sleep 0.01
  done
  [[ "$state" == T* ]] || give_up "the player did not stop"
  sleep 1
  kill -CONT "$player"
  echo "control: the player was stopped for 1 s"
}

defects=0
judged() { # kind arguments...
  local kind=$1 status=0 output
  output="$(python3 "$judge" "$@" 2>&1)" || status=$?
  printf '%s\n' "$output" >>"$report"
  printf '%s\n' "$output"
  # A crash of Python also ends with status 1, so a defect has to be named.
  case "$status" in
    0) ;;
    1) grep -q "^$kind: " <<<"$output" || give_up "the $kind check broke off"
       defects=1 ;;
    *) give_up "the $kind check ended with status $status" ;;
  esac
}

case "$quality" in
  software) limits=(--min-fps 45 --max-gap-ms 300) ;;
  hardware) limits=(--min-fps 57 --max-gap-ms 100 --require-hwdec vaapi --max-cpu-cores 1.5) ;;
  *) give_up "unknown OKP_SMOKE_QUALITY $quality" ;;
esac
: >"$report" || give_up "$report is not writable"

# The AppImage's runtime started the player; the window belongs to the player itself.
player="$(swaymsg -t get_tree -r | jq -er '
  first(.. | objects | select(.app_id? == "com.befeast.okplayer") | .pid)')" ||
  give_up "no window of the player"
if [[ "$control" == muted ]]; then mute; fi

parec --device=okp_smoke.monitor --raw --format=s16le --rate=48000 --channels=2 \
  --latency-msec=50 >"$capture" 2>"$evidence/parec.log" &
recorder=$!
skip=0
for (( attempt=1; attempt<=50; attempt++ )); do
  if [[ -e "$capture" ]]; then skip="$(stat -c %s "$capture")"; fi
  if (( skip >= 96000 )); then break; fi
  sleep 0.1
done
(( skip >= 96000 )) || give_up "the recorder delivers no samples"

ticks_before="$(cpu_ticks)" || give_up "the CPU time of the player is not readable"
since="$(monotonic_ns)"
if [[ "$control" == stalled ]]; then
  sleep 3
  stall
  sleep $(( seconds - 4 ))
else
  sleep "$seconds"
fi
until="$(monotonic_ns)"
ticks_after="$(cpu_ticks)" || give_up "the CPU time of the player is not readable"
(( ticks_after > ticks_before )) || give_up "the player used no CPU time"
hz="$(getconf CLK_TCK)"
cpu="$(awk -v t=$(( ticks_after - ticks_before )) -v hz="$hz" 'BEGIN { print t / hz }')"

# The rest of the sound, and the frames still in the log writer's 1 s batch.
sleep 1.5
kill "$recorder" 2>/dev/null || give_up "the recorder ended early"
wait "$recorder" 2>/dev/null || true
recorder=
cp "${OKP_PRESENT_LOG:?}" "$evidence/presentation.jsonl"

judged video "$evidence/presentation.jsonl" "$since" "$until" --source-fps 60 \
  --cpu-seconds "$cpu" "${limits[@]}"
judged audio "$capture" --seconds "$seconds" --skip-bytes "$skip"
concluded=1
if (( defects )); then
  echo "Playback quality ($quality) FAILED: $(grep -E '^(video|audio): ' "$report" | paste -sd ';')"
  exit 1
fi

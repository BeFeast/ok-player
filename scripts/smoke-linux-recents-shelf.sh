#!/usr/bin/env bash
# X11/Xvfb regression for the Home card grid below the hero card (#702, #1329).
#
# The shelf is a grid of fixed-width cards, and the defect it regressed from was a shelf
# sized by its text: an ellipsized label reports its whole text as its natural width, so a
# long title or a long path used to widen the card holding it and the row came out uneven.
#
# The real player is launched idle over a fixture history that carries exactly the content
# that broke it - a very long title with emoji and hashtags, a short title, a long path, and
# an item with no thumbnail - and the per-plane rectangles the geometry diagnostic publishes
# (#690) are checked: every card rectangle must be the same width, the cards must sit on the
# rows and columns of one grid, the shelf must stay inside its container, and the History
# affordance must stay a control rather than a block sized by whatever space is left. The
# row is held against the page, not against the shelf, which can shrink to one card with the
# others stacked under it (#1624): as many cards side by side as the page has room for, and
# the last one ends above "Recently played". The same must hold while the window is resized.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
ISOLATED_XVFB="$ROOT/scripts/run-linux-isolated-xvfb-session.sh"
ISOLATED_DBUS="$ROOT/scripts/run-linux-isolated-dbus-session.sh"

# What the window is resized to, one after the other: two cards in a row, all of them, more
# room than they need, the one column of a page under 640, and back.
WIDTHS=(700 1280 1900 600 1280 700)
# 224px picture and 6px of padding on each side. Rows of the one column fill the page.
CARD_WIDTH=236
# The outer button gap between cards in home_view.rs (column_spacing=2; each card carries
# 6px internal hover padding on each side, for a 14px visual gap between pictures).
CARD_GAP=2

if [[ "${1:-}" == "--inner" ]]; then
  shift
  BINARY="${1:?missing binary}"
  OUT_DIR="${2:?missing output directory}"

  export GDK_BACKEND=x11
  export GTK_USE_PORTAL=0
  export NO_AT_BRIDGE=1
  export XDG_SESSION_TYPE=x11
  export XDG_CURRENT_DESKTOP=XFCE
  export XDG_STATE_HOME="$OUT_DIR/state"
  export XDG_CONFIG_HOME="$OUT_DIR/config"
  export XDG_CACHE_HOME="$OUT_DIR/cache"
  export LIBGL_ALWAYS_SOFTWARE=1
  export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
  export OKP_FIXED_VIEWPORT_SMOKE=1
  export OKP_DISABLE_MPRIS=1
  export OKP_SKIP_OPEN_INSTALLER=1
  export OKP_SKIP_DEB_SELF_INSTALL=1
  export OKP_SKIP_UPDATE_CHECK=1
  # Posters are placed by file stem, so the shelf renders real thumbnails without a decoder
  # and the one item deliberately left without a poster keeps its placeholder.
  export OKP_POSTER_FIXTURE_DIR="$OUT_DIR/posters"

  xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
  wm_pid=$!
  app_pid=""
  cleanup() {
    [[ -n "$app_pid" ]] && kill "$app_pid" 2>/dev/null || true
    kill "$wm_pid" 2>/dev/null || true
  }
  trap cleanup EXIT

  for _ in $(seq 1 600); do
    if xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id'; then
      break
    fi
    sleep 0.05
  done
  xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id' || {
    echo "xfwm4 did not become ready" >&2
    exit 75
  }

  # Newest value of one key on one part of the geometry record, rounded to whole pixels.
  # Rounding is the "within a pixel" tolerance the card-width check is stated with.
  field() {
    awk -v part="$1" -v key="$2" '
      index($0, "interaction: geometry part=" part " ") == 1 {
        for (i = 1; i <= NF; i++) {
          split($i, pair, "=")
          if (pair[1] == key) { value = pair[2] }
        }
      }
      END { if (value == "" || value == "unknown") { print "" } else { printf "%.0f\n", value } }
    ' "$3"
  }

  # Every rectangle the shelf checks are about, newest value each, for a failure message
  # that names what was actually on screen instead of only what was expected.
  dump_shelf_state() {
    local log="$1" index=0
    echo "--- shelf geometry as last reported ---" >&2
    for part in window welcome home-section-0 home-section-1; do
      echo "$part: $(field "$part" local-x "$log")x$(field "$part" local-y "$log") \
size $(field "$part" w "$log")x$(field "$part" h "$log")" >&2
    done
    while (( index < 8 )); do
      local width
      width="$(field "recent-card-$index" w "$log")"
      [[ -z "$width" ]] && break
      echo "recent-card-$index: at $(field "recent-card-$index" local-x "$log"),\
$(field "recent-card-$index" local-y "$log") size ${width}x$(field "recent-card-$index" h "$log")" >&2
      index=$((index + 1))
    done
    echo "recents-more-0: at $(field recents-more-0 local-x "$log"),$(field recents-more-0 local-y "$log") \
size $(field recents-more-0 w "$log")x$(field recents-more-0 h "$log")" >&2
  }

  # Block until the record stops changing. The reporter publishes only on change, so a
  # sequence number that stops advancing is the layout settling - and asserting before it
  # has would test whatever GTK happened to have allocated mid-startup.
  wait_for_settled() {
    local log="$1" last="" current="" stable=0
    for _ in $(seq 1 240); do
      current="$(field window seq "$log")"
      if [[ -n "$current" && "$current" == "$last" ]]; then
        stable=$((stable + 1))
        if (( stable >= 8 )); then
          return 0
        fi
      else
        stable=0
      fi
      last="$current"
      sleep 0.25
    done
    return 1
  }

  # Fail unless the shelf the record describes is a uniform grid. Called once per window
  # width: a layout that only holds at the width it was designed at is not a grid. Cards may
  # wrap onto later rows, but every card starts on a column the first row opened.
  assert_uniform_shelf() {
    local log="$1" label="$2" expected_cards="$3"
    local width height x y
    local index=0 first_width="" first_y="" first_height="" left="" right=""
    local -a columns=()

    while (( index < expected_cards )); do
      width="$(field "recent-card-$index" w "$log")"
      height="$(field "recent-card-$index" h "$log")"
      x="$(field "recent-card-$index" local-x "$log")"
      y="$(field "recent-card-$index" local-y "$log")"
      [[ -n "$width" && -n "$height" && -n "$x" && -n "$y" ]] || {
        echo "$label: the shelf published no rectangle for card $index" >&2
        return 1
      }
      if [[ -z "$first_width" ]]; then
        first_width="$width"
        first_y="$y"
        first_height="$height"
        left="$x"
        right=$((x + width))
        columns+=("$x")
      else
        (( width >= first_width - 1 && width <= first_width + 1 )) || {
          echo "$label: card $index is ${width}px wide but card 0 is ${first_width}px" >&2
          dump_shelf_state "$log"
          return 1
        }
        if (( y == first_y )); then
          columns+=("$x")
        else
          (( y >= first_y + first_height )) || {
            echo "$label: card $index sits at y=${y}, inside the first row at y=${first_y}" >&2
            dump_shelf_state "$log"
            return 1
          }
          local column on_grid=0
          for column in "${columns[@]}"; do
            if (( x >= column - 1 && x <= column + 1 )); then on_grid=1; fi
          done
          (( on_grid == 1 )) || {
            echo "$label: card $index starts at x=${x}, off the columns ${columns[*]}" >&2
            dump_shelf_state "$log"
            return 1
          }
        fi
        if (( x < left )); then left="$x"; fi
        if (( x + width > right )); then right=$((x + width)); fi
      fi
      index=$((index + 1))
    done

    (( first_width > 0 )) || {
      echo "$label: the cards have no width" >&2
      return 1
    }

    # The columns of the first row sit one card and one gap apart: the flow box hands
    # nothing it has left over to the gutters.
    local column_index=1
    while (( column_index < ${#columns[@]} )); do
      local gap=$(( columns[column_index] - columns[column_index - 1] - first_width ))
      (( gap >= CARD_GAP - 2 && gap <= CARD_GAP + 2 )) || {
        echo "$label: columns ${columns[*]} leave a ${gap}px gutter between ${first_width}px cards" >&2
        dump_shelf_state "$log"
        return 1
      }
      column_index=$((column_index + 1))
    done

    # As many cards in the row as the page has room for between its two gutters.
    local page_x page_w room fitting=1
    page_x="$(field welcome local-x "$log")"
    page_w="$(field welcome w "$log")"
    room=$(( page_w - 2 * (left - page_x) ))
    if (( page_w >= 640 )); then
      (( first_width >= CARD_WIDTH - 1 && first_width <= CARD_WIDTH + 1 )) || {
        echo "$label: the cards are ${first_width}px wide instead of ${CARD_WIDTH}px" >&2
        dump_shelf_state "$log"
        return 1
      }
      fitting=$(( (room + CARD_GAP) / (CARD_WIDTH + CARD_GAP) ))
      (( fitting <= expected_cards )) || fitting=$expected_cards
    fi
    (( ${#columns[@]} == fitting )) || {
      echo "$label: ${#columns[@]} cards side by side where ${fitting} fit in ${room}px" >&2
      dump_shelf_state "$log"
      return 1
    }

    # y and height are from the last card, which is in the lowest row.
    local below
    below="$(field home-section-1 local-y "$log")"
    [[ -n "$below" ]] || {
      echo "$label: Recently played published no rectangle" >&2
      return 1
    }
    (( y + height <= below )) || {
      echo "$label: the cards end at $((y + height)) and cover Recently played, which starts at ${below}" >&2
      dump_shelf_state "$log"
      return 1
    }

    local container_x container_w
    container_x="$(field welcome local-x "$log")"
    container_w="$(field welcome w "$log")"
    [[ -n "$container_x" && -n "$container_w" ]] || {
      echo "$label: the welcome surface published no rectangle" >&2
      return 1
    }
    (( left >= container_x && right <= container_x + container_w )) || {
      echo "$label: the shelf spans ${left}..${right} outside its container" \
        "${container_x}..$((container_x + container_w))" >&2
      dump_shelf_state "$log"
      return 1
    }

    # The affordance that opens History heads the grid. It must be a control, not a
    # block sized by whatever space is left around the cards.
    local more_w more_y more_h
    more_w="$(field recents-more-0 w "$log")"
    more_y="$(field recents-more-0 local-y "$log")"
    more_h="$(field recents-more-0 h "$log")"
    [[ -n "$more_w" && -n "$more_y" && -n "$more_h" ]] || {
      echo "$label: the shelf published no rectangle for the History affordance" >&2
      return 1
    }
    (( more_w > 0 && more_w <= CARD_WIDTH )) || {
      echo "$label: the History affordance is ${more_w}px wide against a ${first_width}px card" >&2
      dump_shelf_state "$log"
      return 1
    }
    (( more_h > 0 && more_h <= CARD_WIDTH )) || {
      echo "$label: the History affordance is ${more_h}px tall against a ${first_width}px card" >&2
      return 1
    }

    printf '%s\n' \
      "${label}_cards=${expected_cards}" \
      "${label}_columns=${#columns[@]}" \
      "${label}_card_width=${first_width}" \
      "${label}_card_row_y=${first_y}" \
      "${label}_shelf_span=${left}..${right}" \
      "${label}_container_span=${container_x}..$((container_x + container_w))" \
      "${label}_more_affordance=${more_w}x${more_h}" >>"$OUT_DIR/results.txt"
  }

  : >"$OUT_DIR/results.txt"

  timeout 180s env OKP_DEBUG_INTERACTIONS=1 "$BINARY" >"$OUT_DIR/app.log" 2>&1 &
  app_pid=$!
  window_id=""
  for _ in $(seq 1 80); do
    window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
    [[ -n "$window_id" ]] && break
    sleep 0.25
  done
  [[ -n "$window_id" ]] || {
    cat "$OUT_DIR/app.log" >&2
    exit 1
  }
  xdotool windowactivate "$window_id" >/dev/null 2>&1 || true

  # A cold GTK start under Xvfb is slow, and the shelf only exists once the welcome model
  # has been built, so wait for the last card rather than a fixed sleep.
  shelf_ready=0
  for _ in $(seq 1 160); do
    if [[ -n "$(field recent-card-3 w "$OUT_DIR/app.log")" ]]; then
      shelf_ready=1
      break
    fi
    sleep 0.25
  done
  (( shelf_ready == 1 )) || {
    echo "the shelf never published a card rectangle" >&2
    cat "$OUT_DIR/app.log" >&2
    exit 1
  }
  # The newest row is the hero card, not a grid card: a fifth card would mean the hero was
  # also repeated in the grid.
  [[ -z "$(field recent-card-4 w "$OUT_DIR/app.log")" ]] || {
    echo "the grid repeated the hero row as a card" >&2
    exit 1
  }

  # Evidence for a human reader when the host has ImageMagick; the checks below are the
  # ones that gate, so a host without it still runs the full regression.
  if command -v import >/dev/null 2>&1; then
    import -window "$window_id" "$OUT_DIR/shelf-start.png" || true
  fi
  wait_for_settled "$OUT_DIR/app.log" || {
    echo "the layout never settled at the default window width" >&2
    exit 1
  }
  assert_uniform_shelf "$OUT_DIR/app.log" start 4 || exit 1

  step=0
  for width in "${WIDTHS[@]}"; do
    step=$((step + 1))
    xdotool windowsize "$window_id" "$width" 800
    resized=0
    for _ in $(seq 1 60); do
      if [[ "$(field welcome w "$OUT_DIR/app.log")" == "$width" ]]; then
        resized=1
        break
      fi
      sleep 0.25
    done
    (( resized == 1 )) || {
      echo "the window never reported the width ${width}" >&2
      exit 1
    }
    wait_for_settled "$OUT_DIR/app.log" || {
      echo "the layout never settled at the width ${width}" >&2
      exit 1
    }
    if command -v import >/dev/null 2>&1; then
      import -window "$window_id" "$OUT_DIR/shelf-$step-$width.png" || true
    fi
    assert_uniform_shelf "$OUT_DIR/app.log" "step${step}_${width}" 4 || exit 1
  done

  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  if awk '/panicked at|fatal runtime error|Aborted|core dumped/ { print FILENAME ":" FNR ":" $0; found = 1 } END { exit !found }' \
      "$OUT_DIR/app.log"; then
    echo "recents-shelf smoke observed a fatal process diagnostic" >&2
    exit 1
  fi

  echo 'fatal_diagnostics=absent' >>"$OUT_DIR/results.txt"
  exit 0
fi

BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-recents-shelf-smoke}"

for tool in xfwm4 xdotool xprop awk timeout python3 ffmpeg; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "Missing required tool: $tool" >&2
    exit 127
  }
done
[[ -x "$BINARY" ]] || { echo "Missing executable: $BINARY" >&2; exit 127; }

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

# The fixture is the operator's case, not a friendly one: the shelf has to survive the
# content, so shortening the text here would hide the very defect this guards.
python3 "$ROOT/scripts/make-linux-recents-fixture.py" "$OUT_DIR"

__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  "$ISOLATED_XVFB" \
  "$OUT_DIR/xvfb-evidence.txt" \
  "$OUT_DIR/xvfb.log" \
  '-screen 0 1920x1000x24 -nolisten tcp' \
  "$ISOLATED_DBUS" \
  "$OUT_DIR/dbus-evidence.txt" \
  "$0" --inner "$BINARY" "$OUT_DIR"

echo "Recents-shelf smoke passed. Results: $OUT_DIR/results.txt"

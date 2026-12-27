#!/usr/bin/env bash
# Display-backed checks for the chrome icon inventory (#733).
#
# The scene `icons-hostile-theme` (scripts/scenes/linux.toml) proves the settings surface draws shipped icons under a
# hostile theme. Two things it cannot show are pinned here by running them, not by
# reading source text:
#
#   inventory  Every name the table claims, and every file the binary ships, is looked
#              up through a real GtkIconTheme with a hostile theme selected, and must
#              come out of the binary.
#   spinner    MediaStateOverlay is driven into its loading state under the same hostile
#              theme. GtkSpinner is the one widget that asks the theme for a name the
#              shell cannot spell out (`process-working-symbolic`), so the stylesheet
#              rule that redirects it is only proven when a spinner actually draws and
#              GTK's own lookup log shows the shipped name and never the standard one.
#
# usage: smoke-linux-chrome-icon-resolution.sh [OUT_DIR]
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${1:-$ROOT/artifacts/manual-ui/linux-chrome-icon-resolution-smoke}"

for tool in xvfb-run cargo grep awk; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "Missing required tool: $tool" >&2
    exit 127
  }
done

# Xvfb must not load a hardware EGL vendor: on hosts with a proprietary driver the GLX
# extension setup crashes the virtual server. Software rendering is all these need.
MESA_EGL_VENDOR=/usr/share/glvnd/egl_vendor.d/50_mesa.json
if [[ -f "$MESA_EGL_VENDOR" ]]; then
  export __EGL_VENDOR_LIBRARY_FILENAMES="$MESA_EGL_VENDOR"
fi
export LIBGL_ALWAYS_SOFTWARE=1
export GSK_RENDERER=cairo
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

run_test() {
  local filter="$1" log="$2"
  (
    cd "$ROOT/rust"
    xvfb-run --auto-servernum -- env GTK_DEBUG=icontheme \
      cargo test -p okp-linux-gtk -- --ignored --test-threads=1 --nocapture "$filter"
  ) >"$log" 2>&1 || {
    echo "$filter failed:" >&2
    tail -n 60 "$log" >&2
    exit 1
  }
  # A filter that matches nothing is a pass for cargo and a silent hole for us.
  grep -q 'test result: ok. 1 passed; 0 failed' "$log" || {
    echo "$filter did not run exactly one passing test" >&2
    tail -n 30 "$log" >&2
    exit 1
  }
}

run_test every_chrome_icon_resolves_from_the_binary_under_a_hostile_theme \
  "$OUT_DIR/inventory.log"

spinner_log="$OUT_DIR/spinner.log"
run_test the_loading_spinner_draws_the_shipped_icon_while_the_host_theme_carries_its_name \
  "$spinner_log"

grep -oE 'looking up icon [a-zA-Z0-9._+-]+' "$spinner_log" | awk '{ print $4 }' | sort -u \
  >"$OUT_DIR/spinner-looked-up.txt"

# The spinner really drew: GTK asked for the shipped name while it did.
grep -qx 'okp-process-working-symbolic' "$OUT_DIR/spinner-looked-up.txt" || {
  echo "the loading spinner never looked up okp-process-working-symbolic" >&2
  cat "$OUT_DIR/spinner-looked-up.txt" >&2
  exit 1
}
# ... and never the standard name, which the hostile theme carries.
if grep -qx 'process-working-symbolic' "$OUT_DIR/spinner-looked-up.txt"; then
  echo "the loading spinner asked the host theme for process-working-symbolic" >&2
  exit 1
fi

printf '%s\n' \
  'inventory_resolved_from_binary=pass' \
  'spinner_drawn=pass' \
  'spinner_icon=okp-process-working-symbolic' \
  'standard_spinner_name_looked_up=0' >"$OUT_DIR/results.txt"
echo "Chrome-icon resolution smoke passed. Results: $OUT_DIR/results.txt"

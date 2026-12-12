#!/usr/bin/env bash
# Source inside the Xvfb session. Aim in the current layout, including the
# compositor's placement of the volume popup. Global coordinates may be unknown.
player_geometry() {
  local log="$1" part="$2" fraction="${3:-}" point
  for _ in {1..20}; do
    point="$(awk -v part="$part" -v fraction="$fraction" '
      $1 == "interaction:" && $2 == "geometry" {
        if ($3 == "part=window") point = ""
        if ($3 != "part=" part) next
        delete fields
        for (i = 4; i <= NF; i++) {
          split($i, pair, "=")
          fields[pair[1]] = pair[2]
        }
        point = ""
        if (fields["interactive"] == 1 && fields["w"] > 0 && fields["h"] > 0 &&
            fields["local-x"] ~ /^-?[0-9]/ && fields["local-y"] ~ /^-?[0-9]/) {
          if (fraction == "") {
            point = sprintf("%.0f %.0f %.0f %.0f", fields["local-x"], fields["local-y"], fields["w"], fields["h"])
          } else {
            point = int(fields["local-x"] + fields["w"] * fraction) " " \
                    int(fields["local-y"] + fields["h"] / 2)
          }
        }
      }
      END { if (point != "") print point }
    ' "$log")"
    if [[ -n "$point" ]]; then
      printf '%s\n' "$point"
      return
    fi
    sleep 0.1
  done
  echo "Missing interactive geometry for $part in $log" >&2
  return 1
}

osc_target() {
  player_geometry "$1" "osc-$2-0" "${3:-0.5}"
}

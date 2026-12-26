# shellcheck shell=bash
# Sourced by the smoke checks. A check waits for what it needs, and not for a time: a busy machine
# takes several times longer than an idle one. The limit only ends a check whose event never comes,
# so it is long, and it says what did not come.
#
#   smoke_wait WHAT PID COMMAND...   until COMMAND succeeds; 1 when PID has ended before that, or
#                                    after OKP_SMOKE_LIMIT seconds (120). "" for PID: no process.
smoke_wait() {
  local what="$1" pid="$2" limit="${OKP_SMOKE_LIMIT:-120}"
  shift 2
  local deadline=$((SECONDS + limit))
  while true; do
    "$@" && return 0
    if [[ -n "$pid" ]] && ! kill -0 "$pid" 2>/dev/null; then
      # It can have done its part and ended between the two looks.
      "$@" && return 0
      echo "the process ended before this came: $what" >&2
      return 1
    fi
    if ((SECONDS >= deadline)); then
      echo "waited $limit s, and this never came: $what" >&2
      return 1
    fi
    sleep 0.1
  done
}

smoke_file_has() {
  grep -qF -- "$2" "$1" 2>/dev/null
}

smoke_file_is_filled() {
  [[ -s "$1" ]]
}

# shellcheck shell=bash
# Sourced by the smoke checks. A check waits for what it needs, and not for a time: a busy machine
# takes several times longer than an idle one. The limit only ends a check whose event never comes,
# so it is long, and it says what did not come.
#
#   smoke_wait WHAT PID COMMAND...   until COMMAND succeeds; 1 when PID has ended before that, or
#                                    after OKP_SMOKE_LIMIT seconds (120). "" for PID: no process.
smoke_wait() {
  local what="$1" pid="$2" limit="${OKP_SMOKE_LIMIT:-120}"
  if [[ -n "${OKP_SMOKE_WITHIN:-}" ]] && ((OKP_SMOKE_WITHIN < limit)); then
    limit="$OKP_SMOKE_WITHIN"
  fi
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

# within SECONDS COMMAND...: the waits of COMMAND have this limit. For what follows an action of the
# viewer: there the long limit would pass a player that answers far too late.
within() {
  local OKP_SMOKE_WITHIN="$1"
  shift
  "$@"
}

# smoke_wait_server PID FILE: until the check's own server has written its port. It has nothing to
# do with the player, and a limit made short for the player is not for it.
smoke_wait_server() {
  OKP_SMOKE_LIMIT=60 smoke_wait "the port of the check's own server" "$1" smoke_file_is_filled "$2"
}

smoke_now_ms() {
  local micro="${EPOCHREALTIME/[.,]/}"
  echo "$((micro / 1000))"
}

# smoke_stamp PID LOG TEXT TIMES: from now on, each line of LOG that has TEXT goes to TIMES with the
# time in ms at which it came. The player does not say when it does something, and a check that only
# looks now and then does not know.
smoke_stamp() {
  tail --pid="$1" -n +1 -F "$2" 2>/dev/null | grep --line-buffered -F -- "$3" |
    while IFS= read -r line; do echo "$(smoke_now_ms) $line"; done >"$4" &
}

smoke_file_has() {
  grep -qF -- "$2" "$1" 2>/dev/null
}

smoke_file_is_filled() {
  [[ -s "$1" ]]
}

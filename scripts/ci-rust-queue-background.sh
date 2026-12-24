#!/usr/bin/env bash
# Run scripts/ci-rust-queue.py beside the other steps of the job.
#
#   ci-rust-queue-background.sh start DIRECTORY   submit the tasks and return at once
#   ci-rust-queue-background.sh wait DIRECTORY    print what it said and exit as it did
#
# `wait` writes `done=true` to $GITHUB_OUTPUT when the queue gave the answer. Without a machine
# there it ends with 0 and without that line, and the job runs the checks in its container.
#
# The short checks of the job need minutes on a busy runner, and the queue's machines can
# work meanwhile. When the job ends early, its container goes and the tasks are withdrawn.
set -uo pipefail
directory="${2:?usage: ci-rust-queue-background.sh start|wait DIRECTORY}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Nobody collects an orphan that ended in the job's container: it stays as a zombie, and
# `kill -0` still finds it.
runs() {
  local state
  state="$(sed -n 's/^State:[[:space:]]*\(.\).*/\1/p' "/proc/$1/status" 2>/dev/null)"
  [[ -n "$state" && "$state" != [ZX] ]]
}

case "${1:-}" in
  start)
    mkdir -p "$directory"
    # A session of its own and no open pipe, so that the step can end before it does.
    setsid bash -c '
      python3 -B "$1/ci-rust-queue.py" >"$2/output.log" 2>&1
      echo "$?" >"$2/exit.part" && mv "$2/exit.part" "$2/exit"
    ' queue "$here" "$directory" </dev/null >/dev/null 2>&1 &
    echo "$!" >"$directory/pid"
    echo "Clippy and the tests are on their way to the build queue."
    ;;
  wait)
    pid="$(cat "$directory/pid" 2>/dev/null)" || {
      echo "INFRASTRUCTURE, not a test failure: nothing was sent to the build queue." >&2
      exit 75
    }
    while [[ ! -f "$directory/exit" ]]; do
      if ! runs "$pid"; then
        # It may have ended between the two looks.
        [[ -f "$directory/exit" ]] && break
        cat "$directory/output.log" 2>/dev/null
        echo "INFRASTRUCTURE, not a test failure: the process that waits for the build queue is gone." >&2
        exit 75
      fi
      sleep 1
    done
    cat "$directory/output.log"
    status="$(cat "$directory/exit")"
    if [[ "$status" == 3 ]]; then
      echo "::warning::The build queue has no machine. Clippy and the tests run in this container."
      exit 0
    fi
    echo "done=true" >>"$GITHUB_OUTPUT"
    exit "$status"
    ;;
  *)
    echo "usage: ci-rust-queue-background.sh start|wait DIRECTORY" >&2
    exit 64
    ;;
esac

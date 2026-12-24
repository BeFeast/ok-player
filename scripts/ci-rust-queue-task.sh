#!/usr/bin/env bash
# One build queue task of the Linux checks:
#   ci-rust-queue-task.sh TASK [VARIABLE]
#
# TASK is a task of ci-rust-check.sh, or smokes-PART-of-PARTS for one part of ci-smokes.py.
#
# VARIABLE names the environment variable that is 1 on a machine the queue deletes after
# the task. Such a machine gets the packages and the toolchain first. Any other machine is
# somebody's: nothing is installed there.
#
# scripts/ci-rust-queue.py starts it and reads the "okp-queue-task:" lines. The last one is
# the only proof that a non-zero exit came from the checks and not from the queue.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
task="${1:?usage: ci-rust-queue-task.sh TASK [VARIABLE]}"

# The queue's profile selects another toolchain through this variable.
export RUSTUP_TOOLCHAIN=1.98.1
export CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0
# As in the job's container: no download of the player's own tools, no real desktop.
export OKP_MANAGED_TOOLS=off
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR
[[ -d "${HOME:-}/.cargo/bin" ]] && export PATH="$HOME/.cargo/bin:$PATH"

# Both tasks may share the machine, and two package installations at once fail.
install_all() (
  set -e
  flock 9
  ./scripts/ci-linux-deps.sh
  # The container's image brings the rest of the list. Only what is absent: an upgrade of
  # what the machine has takes half a minute and changes no check.
  packages="$(./scripts/ci-rust-requirements.sh packages)"
  mapfile -t packages <<<"$packages"
  sudo apt-get install -y --no-upgrade "${packages[@]}"
  rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal -c clippy --no-self-update
) 9>"$HOME/.okp-queue-install.lock"

disposable="${2:-}"
if [[ -n "$disposable" && "${!disposable:-}" == 1 ]]; then
  echo "okp-queue-task: $task installs its requirements on a disposable machine"
  install_all 2>&1 </dev/null
  status=$?
  if ((status)); then
    echo "okp-queue-task: $task not started, the installation failed with exit $status"
    exit 69
  fi
fi

if ! ./scripts/ci-rust-requirements.sh workspace 2>&1; then
  echo "okp-queue-task: $task not started"
  exit 78
fi
echo "okp-queue-task: $task started"
if [[ "$task" =~ ^smokes-([0-9]+)-of-([0-9]+)$ ]]; then
  python3 -B scripts/ci-smokes.py run "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" 2>&1
else
  bash scripts/ci-rust-check.sh "$task" 2>&1
fi
status=$?
echo "okp-queue-task: $task finished exit=$status"
exit "$status"

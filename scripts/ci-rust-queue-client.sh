#!/usr/bin/env bash
# Connect this job's container to the build queue and fetch the queue's client.
#
# Reads the four OKP_QUEUE_ secrets, which only the step that calls this script gets. The key can do two things: fetch the client and submit a task of
# this project to a machine that is deleted afterwards.
#
# Says `ready=true` in $GITHUB_OUTPUT when the client is there. Anything else is not an
# error: the job then runs Clippy and the tests in its container, as it does for a fork.
# The log of this job is public. Nothing ssh says is printed, since it names the host.
set -uo pipefail
umask 077

unavailable() {
  echo "::warning::The build queue is not available: $1. Clippy and the tests run in this container."
  echo "ready=false" >>"$GITHUB_OUTPUT"
  exit 0
}

for name in OKP_QUEUE_KEY OKP_QUEUE_KNOWN_HOSTS OKP_QUEUE_HOST OKP_QUEUE_USER; do
  [[ -n "${!name:-}" ]] || unavailable "$name is not set"
done
command -v ssh >/dev/null || unavailable "this container has no ssh"

config="$HOME/.config/build-slot"
client="$HOME/.local/bin/build-slot"
mkdir -p "$HOME/.ssh" "$config" "$HOME/.local/bin" || unavailable "its folders cannot be made"
printf '%s\n' "$OKP_QUEUE_KEY" >"$HOME/.ssh/okp-queue"
printf '%s\n' "$OKP_QUEUE_KNOWN_HOSTS" >"$HOME/.ssh/okp-queue-hosts"
cat >>"$HOME/.ssh/config" <<CONFIG
Host okp-queue
  HostName $OKP_QUEUE_HOST
  User $OKP_QUEUE_USER
  IdentityFile ~/.ssh/okp-queue
  IdentitiesOnly yes
  UserKnownHostsFile ~/.ssh/okp-queue-hosts
  StrictHostKeyChecking yes
  ConnectTimeout 15
CONFIG
printf 'HOST=okp-ci\nCOORDINATOR=okp-queue\n' >"$config/config"

timeout 60 ssh -T -o BatchMode=yes okp-queue fetch-client >"$client" 2>/dev/null </dev/null ||
  unavailable "it does not answer"
[[ "$(head -c 2 "$client")" == '#!' ]] || unavailable "it sent something that is not the client"
chmod 700 "$client"

echo "BUILD_SLOT_CONFIG_DIR=$config" >>"$GITHUB_ENV"
echo "$HOME/.local/bin" >>"$GITHUB_PATH"
echo "ready=true" >>"$GITHUB_OUTPUT"
echo "The build queue answers. Clippy and the tests run on its machines."

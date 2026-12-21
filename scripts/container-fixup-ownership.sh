#!/usr/bin/env bash
# Runs INSIDE the packaging container, after the build, to hand the outputs
# back to the host user.
#
# The right decision is observable from the bind mount itself, independent of
# which runtime (docker/podman, rootful/rootless) is driving:
#   - rootful runtime: the mounted workspace keeps its host owner (non-zero
#     uid) while we run as real root -> chown the outputs to that owner.
#   - rootless runtime: the invoking host user is mapped to in-container root,
#     so the workspace appears owned by uid 0 and the outputs are already
#     correctly owned on the host. A chown to any other uid would remap them
#     onto a subordinate uid the host user cannot write (the mktemp
#     Permission denied that killed the first container candidate).
set -euo pipefail
WORKSPACE="${1:?usage: container-fixup-ownership.sh <workspace> <path>...}"
shift
(( $# > 0 )) || { echo "container-fixup-ownership: no output paths given" >&2; exit 2; }

owner="$(stat -c %u -- "$WORKSPACE")"
group="$(stat -c %g -- "$WORKSPACE")"

if [[ "$owner" == 0 ]]; then
  echo "container-fixup-ownership: workspace appears root-owned (rootless mapping) - outputs already belong to the host user, skipping chown"
  exit 0
fi

workspace_abs="$(cd -- "$WORKSPACE" && pwd -P)"

# Collect workspace-relative output paths and every non-symlink directory
# ancestor strictly between the workspace root and each output (#1262).
declare -A ancestor_dirs=()
output_paths=()

for rel in "$@"; do
  if [[ "$rel" == /* ]]; then
    abs="$(realpath -ms -- "$rel")"
  else
    abs="$(realpath -ms -- "$WORKSPACE/$rel")"
  fi
  case "$abs" in
    "$workspace_abs"/*) ;;
    *)
      echo "container-fixup-ownership: path escapes workspace: $rel" >&2
      exit 1
      ;;
  esac
  output_paths+=("$abs")

  cur="$(dirname -- "$abs")"
  while [[ "$cur" != "$workspace_abs" ]]; do
    case "$cur" in
      "$workspace_abs"/*) ;;
      *)
        echo "container-fixup-ownership: ancestor escapes workspace: $cur" >&2
        exit 1
        ;;
    esac
    if [[ -L "$cur" ]]; then
      echo "container-fixup-ownership: refusing symlink ancestor: $cur" >&2
      exit 1
    fi
    ancestor_dirs["$cur"]=1
    cur="$(dirname -- "$cur")"
  done
done

for dir in "${!ancestor_dirs[@]}"; do
  if [[ -e "$dir" || -L "$dir" ]]; then
    chown "$owner:$group" -- "$dir"
  fi
done

chown -R "$owner:$group" -- "${output_paths[@]}"
echo "container-fixup-ownership: outputs chowned to $owner:$group (rootful runtime)"
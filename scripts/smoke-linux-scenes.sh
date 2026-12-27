#!/usr/bin/env bash
# The Linux scenes: every row of scripts/scenes/linux.toml, drawn and compared (#739).
#
#   smoke-linux-scenes.sh [OPTION...] [BINARY [OUT_DIR [SCENE...]]]
#
# Options, and how to add a scene or accept a new appearance: scripts/scenes/README.md.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
exec python3 -B "$ROOT/scripts/scenes/harness.py" --table "$ROOT/scripts/scenes/linux.toml" "$@"

#!/usr/bin/env bash
# Prepares an Ubuntu 24.04 container (for example a Codex cloud environment) to build
# the Linux shell and capture its screens headless. Safe to run more than once.
#
#   bash docs/codex-tasks/ui-ux-audit/setup.sh
#
# Needs network (apt, rustup, crates.io). OKP_SETUP_BUILD=0 skips the warm-up build.
set -euo pipefail

TASK_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$TASK_DIR/../../.." && pwd)"
TOOLCHAIN=1.98.1

SUDO=""
if [[ "$(id -u)" -ne 0 ]]; then SUDO="sudo"; fi
export DEBIAN_FRONTEND=noninteractive

echo "== apt packages"
$SUDO apt-get update -q
$SUDO apt-get install -y -q --no-install-recommends \
  ca-certificates curl git build-essential pkg-config cmake ninja-build \
  libgtk-4-dev libadwaita-1-dev libmpv-dev libgl1-mesa-dev libegl1-mesa-dev libglx-dev \
  libgl1-mesa-dri libwayland-dev wayland-protocols libglib2.0-bin \
  mpv ffmpeg dbus dbus-x11 xvfb xauth xfwm4 xdotool x11-utils x11-xserver-utils imagemagick \
  fonts-dejavu-core fonts-noto-core adwaita-icon-theme hicolor-icon-theme \
  jq ripgrep python3

echo "== rust $TOOLCHAIN"
if ! command -v rustup >/dev/null 2>&1 && [[ ! -x "$HOME/.cargo/bin/rustup" ]]; then
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
fi
# shellcheck disable=SC1091
source "$HOME/.cargo/env"
rustup toolchain install "$TOOLCHAIN" --profile minimal --component rustfmt --component clippy
rustup default "$TOOLCHAIN"
grep -qs 'cargo/env' "$HOME/.bashrc" || echo 'source "$HOME/.cargo/env"' >>"$HOME/.bashrc"

echo "== crates"
cargo fetch --locked --manifest-path "$ROOT/rust/Cargo.toml"

if [[ "${OKP_SETUP_BUILD:-1}" == "1" ]]; then
  echo "== warm-up build of okp-linux-gtk"
  cargo build --locked --manifest-path "$ROOT/rust/Cargo.toml" -p okp-linux-gtk
fi

echo "== versions"
pkg-config --modversion gtk4
rustc --version
command -v import convert xvfb-run xdotool
echo "setup.sh: done"

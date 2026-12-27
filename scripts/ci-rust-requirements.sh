#!/usr/bin/env bash
# What a machine that was not provisioned by scripts/ci-linux-deps.sh must already have.
#
#   ci-rust-requirements.sh workspace   to run Clippy and the workspace tests
#   ci-rust-requirements.sh runner      to run the other steps of the required job
#   ci-rust-requirements.sh packages    prints the packages of the workspace list
#
# Several Rust tests pass without checking anything when a desktop tool is absent (gio,
# xdg-mime, xdg-open, ffmpeg), so a missing line here is a stop, not a warning. This script
# installs nothing. It prints everything that is missing at once and exits 78.
set -uo pipefail

TOOLCHAIN=1.98.1

# KIND PROBE PACKAGE. Every package that ci-linux-deps.sh installs has a line, and so do the
# ones that arrive there as dependencies or with the image and that a build script or a test
# calls. cmd: a program on PATH, "a|b" is either; pc: a pkg-config module, with an optional
# minimum version; run: a command that must succeed.
workspace='
cmd cc build-essential
cmd c++ build-essential
cmd make build-essential
cmd pkg-config pkg-config
pc gtk4 libgtk-4-dev
pc libadwaita-1 libadwaita-1-dev
pc mpv>=1.109 libmpv-dev
pc gl libgl1-mesa-dev
pc egl libegl1-mesa-dev
pc glx libglx-dev
pc x11 libx11-dev
pc wayland-client libwayland-dev
pc wayland-egl libwayland-dev
pc wayland-protocols wayland-protocols
cmd wayland-scanner libwayland-bin
cmd glib-compile-resources libglib2.0-dev-bin
cmd mpv mpv
cmd ffmpeg ffmpeg
cmd ffprobe ffmpeg
cmd cmake cmake
cmd ninja ninja-build
cmd appstreamcli appstream
run appstreamcli,compose,--help appstream-compose
cmd mksquashfs squashfs-tools
cmd unsquashfs squashfs-tools
cmd unzip unzip
cmd dbus-daemon dbus
cmd dbus-run-session dbus
cmd gio libglib2.0-bin
cmd gdbus libglib2.0-bin
cmd xdg-mime xdg-utils
cmd xdg-open xdg-utils
cmd update-desktop-database desktop-file-utils
cmd Xvfb xvfb
cmd xauth xauth
cmd xfwm4 xfwm4
cmd xdotool xdotool
cmd xprop x11-utils
cmd xwininfo x11-utils
cmd xrandr x11-xserver-utils
cmd magick|convert imagemagick
run python3,-c,open("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf") fonts-dejavu-core
cmd gpg gnupg
run python3,-c,import~yaml python3-yaml
cmd git git
cmd jq jq
cmd curl curl
cmd ps procps
cmd flock util-linux
cmd mcookie util-linux
cmd timeout coreutils
run cargo,clippy,--version clippy@toolchain
'
runner='
cmd build-slot build-queue-client
cmd git git
cmd jq jq
cmd node nodejs
run python3,-c,import~yaml python3-yaml
run /usr/bin/python3,-c,import~yaml python3-yaml
run cargo,fmt,--version rustfmt@toolchain
'

case "${1:-}" in
  workspace) table="$workspace" ;;
  runner) table="$runner" ;;
  packages)
    while read -r _ _ package; do
      [[ -z "$package" || "$package" == *@toolchain ]] || echo "$package"
    done <<<"$workspace"
    exit 0
    ;;
  *) echo "usage: ci-rust-requirements.sh workspace|runner|packages" >&2; exit 64 ;;
esac

export RUSTUP_TOOLCHAIN="$TOOLCHAIN"
missing=()
present() {
  local kind="$1" probe="$2" name
  case "$kind" in
    cmd)
      for name in ${probe//|/ }; do
        command -v "$name" >/dev/null 2>&1 && return 0
      done
      return 1
      ;;
    pc) pkg-config --exists "${probe/>=/ >= }" >/dev/null 2>&1 ;;
    run)
      local -a words
      IFS=, read -r -a words <<<"$probe"
      "${words[@]//\~/ }" >/dev/null 2>&1 </dev/null
      ;;
    *) return 1 ;;
  esac
}
while read -r kind probe package; do
  [[ -n "$kind" ]] || continue
  present "$kind" "$probe" || missing+=("$probe ($package)")
done <<<"$table"

# The version that answers, not the one asked for: a PATH with a toolchain's own bin
# directory ignores RUSTUP_TOOLCHAIN.
for tool in cargo rustc; do
  version="$("$tool" --version 2>/dev/null)" || version=
  [[ "$version" == "$tool $TOOLCHAIN "* ]] ||
    missing+=("$tool $TOOLCHAIN (rustup toolchain install $TOOLCHAIN --profile minimal -c clippy -c rustfmt; found: ${version:-none})")
done

if ((${#missing[@]})); then
  echo "This machine cannot run the check. Missing:" >&2
  printf '  - %s\n' "${missing[@]}" >&2
  exit 78
fi
echo "All ${1} requirements are present, Rust $TOOLCHAIN."

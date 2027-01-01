#!/usr/bin/env bash
# Packages for both jobs of .forgejo/workflows/rust.yml.
set -euo pipefail

sudo apt-get update
# The job container is thrown away afterwards, so the large Docker install skips
# durability syncs (#1235, #1268). The image already sets dpkg's force-unsafe-io, yet
# the install still makes ~26k fsync calls (dpkg database journal, triggers, maintainer
# scripts); on a runner with a slow disk they turned 78 s into 13-28 min. eatmydata
# turns them into no-ops for this one process tree only. Hosts without /.dockerenv keep
# the defaults, nothing persistent is written, and a failed eatmydata install falls back
# to plain apt.
apt_prefix=()
if [[ -f /.dockerenv ]] && sudo apt-get install -y --no-install-recommends eatmydata; then
  apt_prefix=(eatmydata)
fi

# One list for both jobs: several Rust tests pass without checking anything when a desktop
# tool is absent, so a shorter list for the gate could quietly weaken it. dbus backs the
# mock-portal file-reveal tests; xvfb, xfwm4 and xdotool back the display-backed smokes,
# and the scene baselines are drawn with DejaVu.
# Permanent build queue machines install nothing: give a new package a line in
# ci-rust-requirements.sh too.
sudo "${apt_prefix[@]}" apt-get install -y \
  build-essential pkg-config libgtk-4-dev libadwaita-1-dev libmpv-dev libgl1-mesa-dev \
  libegl1-mesa-dev libglx-dev mpv ffmpeg cmake ninja-build appstream appstream-compose \
  squashfs-tools unzip dbus xvfb xfwm4 xdotool x11-utils x11-xserver-utils imagemagick \
  fonts-dejavu-core gnupg python3-yaml "$@"

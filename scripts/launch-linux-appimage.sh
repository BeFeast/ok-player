#!/bin/sh
set -eu

root="${XDG_DATA_HOME:-$HOME/.local/share}/ok-player"
if [ "${1:-}" = '--update' ]; then
  shift
  exec python3 "$root/linux-appimage.py" update "$@"
fi

if [ ! -c /dev/fuse ]; then
  export APPIMAGE_EXTRACT_AND_RUN=1
fi
export OKP_MANAGED_APPIMAGE=1 OKP_SKIP_UPDATE_CHECK=1
# A build that went in when the player closed starts here for the first time. The updater of the build
# before watches that, and goes back when no window opens.
if "$root/first-start/okp-updater" works 2>/dev/null; then
  exec "$root/first-start/okp-updater" first-start "$root" "$@"
fi
exec flock --shared "$root/.appimage.lock" "$root/OK-Player.AppImage" "$@"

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
# A build that went in when the player closed has not opened here yet. The updater of the build before tries
# it, with what is to be opened, and says what is to be done then.
limit=90
if [ -d "$root/first-start" ]; then
  limit=10 # that updater has waited itself
  code=0
  "$root/first-start/okp-updater" first-start "$root" "$@" || code=$?
  case "$code" in
    113 | 126 | 127) ;;
    114)
      if IFS= read -r OKP_UPDATE_RESTART_ERROR 2>/dev/null <"$root/update-problem"; then
        export OKP_UPDATE_RESTART_ERROR
      fi
      ;;
    *) exit "$code" ;;
  esac
fi
# An updater has this lock while it tries a build. One that hangs keeps nobody from the player.
# The file is tried in a shell of its own first, because an `exec` that cannot open it ends some shells.
if command -v flock >/dev/null && ( : 9>>"$root/.appimage.lock" ) 2>/dev/null; then
  exec 9>>"$root/.appimage.lock"
  flock --shared --timeout "${OKP_UPDATER_LIMIT:-$limit}" 9 || exec 9>&-
fi
exec "$root/OK-Player.AppImage" "$@"

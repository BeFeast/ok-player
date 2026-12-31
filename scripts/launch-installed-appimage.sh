#!/bin/sh
# OK Player launcher, written by the AppImage's own installer.
root=${0%/*}
if [ ! -c /dev/fuse ]; then
    APPIMAGE_EXTRACT_AND_RUN=1
    export APPIMAGE_EXTRACT_AND_RUN
fi
OKP_MANAGED_APPIMAGE=1
OKP_SKIP_UPDATE_CHECK=1
export OKP_MANAGED_APPIMAGE OKP_SKIP_UPDATE_CHECK
# A build that went in when the player closed has not opened here yet. The updater of the build before tries
# it, with what is to be opened, and says what is to be done then.
if [ -d "$root/first-start" ]; then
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
# An updater has this lock while it tries a build, for a minute at most. One that hangs keeps nobody from the player.
for flock in /usr/bin/flock /bin/flock; do
    if [ -x "$flock" ]; then
        "$flock" --shared --timeout "${OKP_UPDATER_LIMIT:-90}" "$root/.appimage.lock" -c : || break
        exec "$flock" --shared "$root/.appimage.lock" "$root/OK-Player.AppImage" "$@"
    fi
done
exec "$root/OK-Player.AppImage" "$@"

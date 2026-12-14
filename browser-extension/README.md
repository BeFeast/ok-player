# Open in OK Player browser integration

This directory contains the browser integration for Chrome, Chromium and
Helium on Linux and macOS. It adds **Open in OK Player** to link, video, page, and extension-action context
menus. Clicking the toolbar action opens the current page too.

The extension has a stable Chromium ID,
`mckhcemmkmogggicmpfkmpgekeagegnl`, derived from the public key in
`extension/manifest.json`. The installer binds the native host to that one ID.
The only extension permissions are `activeTab`, `contextMenus`, and
`nativeMessaging`; there are no host permissions or content scripts.

## What is sent

- A link click sends the original HTTP or HTTPS link, including its query,
  fragment, and Unicode text.
- A video click sends the page URL on supported YouTube, TikTok, Instagram,
  Facebook, X/Twitter, and `fb.watch` pages. A `blob:` video also uses its page
  URL. On another site, an ordinary HTTP or HTTPS video source is sent instead.
- A page-menu or toolbar-action click sends the current HTTP or HTTPS page.

Each click makes one native request. The Python host validates one bounded
UTF-8 JSON message and starts the configured OK Player executable with the URL
as its only argument. It does not use a shell. Child standard output and error
are kept away from the native-messaging stream. A successful response means
only that the launch request started; it does not claim playback succeeded.

The existing OK Player CLI and its single-instance handoff remain responsible
for opening the URL and recording it in player history. This integration does
not add a local server, downloader, browser-cookie access, remote-control
commands, or a global HTTP/HTTPS handler.

The browser uses native messaging on both platforms. On Linux the host starts
the configured executable directly. On macOS the host opens an
[`ok-player://` link](../docs/ok-player-links.md) with the configured app.

## Chrome quick start and updates

Use the `browser-extension` directory from a current checkout or extracted
package. Run the commands from its parent directory. Install OK Player and
Python 3 first. This installer supports macOS and Linux. Windows does not
have a native host installer yet.

**First use** — run once per computer, OS user and browser:

```sh
python3 browser-extension/install.py --user-home "$HOME" --browser chrome --apply
```

In each Chrome profile, open `chrome://extensions`, enable **Developer mode**,
click **Load unpacked** and select the installed directory printed by the
command. Keep that directory in place. Do not select the source or ZIP.

- macOS — press Shift-Command-G in the picker and paste
  `~/Library/Application Support/OK Player/browser-extension/chrome/extension`.
- Linux — select `~/.local/share/ok-player/browser-extension/chrome/extension`.
  For an AppImage or another launcher outside `~/.local/bin/ok-player`,
  add `--player "/absolute/path/to/OK Player.AppImage"` to the install command.

**Update** — get the latest package and run its installer:

```sh
python3 browser-extension/install.py --user-home "$HOME" --browser chrome --update
```

On `chrome://extensions`, click **Reload** (circular arrow) on **Open in OK
Player** in each profile. The icon is included in version 1.0.1. If you want
it always visible, open the Extensions menu and pin it. Updating the desktop
app alone does not refresh this unpacked extension.

The update uses the original directory and ID. It refreshes the extension
and native host script, keeps the player path, native host registration,
Helium flags and original uninstall backups, and refuses to overwrite local
edits to the packaged files. If interrupted, rerun the same command to
recover the previous files and finish the update. If you loaded a source directory manually,
use **Load unpacked** with the installed directory after the first install.
For another supported browser, use `--browser chromium` or `--browser helium`
in both commands. Helium on Linux with `--load-extension` can also pick up
the change on its next restart. These commands leave the browser running.

## Install

Install OK Player first. The default launcher is the per-user GTK wrapper at
`USER_HOME/.local/bin/ok-player`; use `--player` when the installed executable
is elsewhere. Every path supplied to the installer must be absolute.

Preview a Helium install without changing files:

```sh
python3 browser-extension/install.py \
  --user-home /home/alice \
  --browser helium \
  --dry-run
```

Apply it and ask the Helium Linux wrapper to sideload the unpacked extension on
its next launch:

```sh
python3 browser-extension/install.py \
  --user-home /home/alice \
  --browser helium \
  --load-extension \
  --apply
```

Helium's default native-host directory is
`/home/alice/.config/net.imput.helium/NativeMessagingHosts`. The optional flag
is added to `/home/alice/.config/helium-browser-flags.conf`, which the Helium
Linux wrapper reads. Existing flag lines are retained. This command neither
starts nor restarts Helium; close and relaunch it yourself when appropriate.

For Chromium:

```sh
python3 browser-extension/install.py \
  --user-home /home/alice \
  --browser chromium \
  --apply
```

Chromium's default native-host directory is
`/home/alice/.config/chromium/NativeMessagingHosts`. Open
`chrome://extensions`, enable Developer mode, choose **Load unpacked**, and
select the installed directory printed by the installer:

```text
/home/alice/.local/share/ok-player/browser-extension/chromium/extension
```

The installer does not operate the browser UI. Installing a native manifest or
desktop entry alone does not install the extension.

Use `--browser-config-dir /absolute/path` for a non-default browser config
root, `--browser-flags-file /absolute/path` for a non-default Helium wrapper
flags file, and `--player /absolute/path/to/ok-player` for another installed
launcher. Only the Helium mode accepts `--load-extension`.

The installer records prior contents before replacing any managed file. It
refuses symbolic links, oversized backups, and later-modified managed files.
Uninstall restores pre-existing files. If the Helium flags file changed after
installation, uninstall removes only the exact line it added and leaves other
lines alone.

### macOS

Install OK Player.app first, in `~/Applications` or `/Applications`. The
installer detects macOS by itself (`--platform macos` forces it) and accepts
`chrome`, `chromium` and `helium`:

```sh
python3 browser-extension/install.py \
  --user-home /Users/alice \
  --browser chrome \
  --apply
```

It writes, all per user and with no administrator rights:

- the extension to
  `/Users/alice/Library/Application Support/OK Player/browser-extension/chrome/extension`;
- the native host and its configuration next to it, under `.../chrome/host`;
- the native manifest to
  `/Users/alice/Library/Application Support/Google/Chrome/NativeMessagingHosts`
  (`Chromium` and `net.imput.helium` for the other two browsers);
- the install record under `.../OK Player/browser-extension/state`.

Then open `chrome://extensions`, turn on Developer mode, choose **Load
unpacked** and select the extension directory the installer prints. Branded
Chrome no longer honours `--load-extension`, so `--load-extension` stays a
Helium-on-Linux option.

`--player` takes the absolute path of `OK Player.app`. The installer refuses an
app whose `Info.plist` does not register the `ok-player` URL scheme, because on
macOS the native host never starts the executable itself: it runs
`/usr/bin/open -a "<app>" "ok-player://open?url=…"` (`add` and `next` with `-g`,
so the player stays in the background). Launch Services hands the link to the
running player, or starts it, so a click never starts a second instance. The
link follows [`docs/ok-player-links.md`](../docs/ok-player-links.md).

Chrome starts the native host with `/usr/bin/env python3`, which on macOS is the
`python3` of the Xcode Command Line Tools. Install them (`xcode-select
--install`) if they are missing.

On YouTube and YouTube Music the player itself shows the site's own menu on a
right click. **Open in OK Player** is on video and playlist links (thumbnails,
titles), in the page menu, and on the toolbar button; a second right click on
the YouTube player shows the browser menu.

## Remove or roll back

Both commands restore the files from before the initial installation,
including after an update. They do not switch to the previous extension version.

```sh
python3 browser-extension/install.py \
  --user-home /home/alice \
  --browser helium \
  --uninstall
```

```sh
python3 browser-extension/install.py \
  --user-home /home/alice \
  --browser helium \
  --rollback
```

Restart the browser yourself after removal. No GUI is launched by the
installer.

## Playback and privacy boundaries

OK Player receives the public page or media URL, not the browser's authenticated
session. Private, paywalled, age-gated, region-limited, or login-required media
may fail even when it plays in the browser. The extension and native host never
inspect browsing data or transfer cookies; the installer reads only the exact
native-host and optional flags files that it backs up or changes. Unsupported
schemes, option-looking values, control characters, malformed URLs, and
oversized requests are rejected before player launch. Missing helper and player
installations open an extension-owned page with a corrective action.

## Focused tests

No package installation is required:

```sh
node --test browser-extension/tests/bridge.test.mjs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover \
  -s browser-extension/tests -p 'test_*.py' -v
```

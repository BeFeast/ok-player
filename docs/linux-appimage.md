# Linux AppImage delivery

OK Player ships a single x86_64 AppImage. The builder uses the Debian 13 ABI baseline,
the pinned bundled libmpv runtime, and the existing AppImage packager. Install GTK4,
libadwaita and the graphics drivers from your distribution. The launcher uses FUSE when
available and falls back to extraction when the FUSE device is absent.

## Install and update

Clone the canonical Forgejo repository and run `./scripts/install-linux-appimage.sh beta`.
The launcher is `~/.local/bin/ok-player`. It forwards files and URI arguments to the managed
AppImage under `$XDG_DATA_HOME/ok-player` (default `~/.local/share/ok-player`). The installer
registers the application and `ok-player://` desktop handler for the user.

**Settings → Updates** shows the selected channel, running build, last check, and
available build. Automatic checks run at launch, every 28 minutes, and on activation
with a five-minute throttle. **New builds** says what follows:

- **In the background** (the default) downloads and verifies the build and starts it once with
  `--self-check`: no window, an empty profile, at most a minute. Its libraries have to load, libmpv has
  to open, and it has to name its build and source. One that passes waits in `waiting/<number>/`, and the
  title bar says **Close to update**. One that falls or names another build is refused. One that does not
  answer in time, is ended by somebody or finds the disk full is tried again after the next start of the
  player, without a download, and is refused after the third time. Closing the player ends the check, and
  that does not count.
- **Ask first** only says that there is a build.
- **Off** makes no automatic checks.

The choice is in `update-mode`. A profile that had automatic checks switched off begins with **Off**.

### How a new build goes in

The player updates itself in a way that leaves the link `OK-Player.AppImage` on a build that has opened a
window on this computer. It moves to a new one only when that has done the same, so whatever ends such an
update, at whatever step, the next start opens a player. `ok-player --update` is different: it moves the link
at once, to a build that nobody has tried here.

1. **At the close.** When the last open player has gone, a helper asks the signed channel once more, reads
   the choices in Settings, the launchers, the link and the bytes again, and moves the build to
   `builds/<number>/`. It is the candidate now: `first-start/` has a note with its SHA-256, and a copy of the
   updater of the build that is installed. Nothing goes in while another player is open, when the channel
   does not answer or names another build, when the link no longer names the build of the player that closed,
   or when the player ends by a signal.
2. **At the next start** the launcher hands the files to that updater. It checks the bytes and starts the
   candidate from its folder. With the first frame of its window the link moves to it. A window that is
   minimized or that the desktop has suspended paints none, and there it is enough that the player still
   answers after five seconds.
3. **When it does not open** within a minute, or ends before, the build before opens with the same files
   and a line that says why, and the candidate is refused.

A second click waits for what comes of the first one, and its file opens in the player that is left. A start
does not count when the player finds no display, when somebody ends it, or when a player is open already and
gets the files. One that nobody saw the end of, or that ended in order but without a window, is tried once
more and then refused. A newer build takes the place of the candidate, and one that the channel withdraws goes
with the next check. A player that is opened past the launcher is the build before; Settings says that the new
one opens with the next start from the launcher.

Whatever hangs, a click starts a player after a minute and a half at the latest. The longest way there:

| What is waited for | At most |
|---|---|
| the first start of another click; one that took longer than 5 s is not followed by a second try | 65 s |
| the lock of `update-verdicts`, before the candidate starts and after it | 5 s each |
| the window of the candidate | 60 s |
| a process that does not end when it is told to | 2 s |
| `.appimage.lock`, in the launcher, after the updater | 10 s |
| `.appimage.lock`, in the launcher, when no build waits for its first start | 90 s |

The first line and the ones for the candidate do not add up: a click that has waited long for another one
does not try the candidate itself. When an updater hangs for good with the lock of `update-verdicts`, each
click waits 5 s, opens the build before and says why in the journal. The candidate stays.

The launcher is a file of its own. The ones that shipped before are brought up to date when the player
starts. With one that you wrote yourself nothing goes in by itself.

`update-verdicts` has what is known of each build here, by its SHA-256. When a new build has opened,
`builds/` keeps it, the one before and the last one between them that was left. Folders are removed only when
they have the mark of an updater and nothing of somebody else in them, and never a build whose `release.json`
says `"local": true`.

**Install & Relaunch** verifies and stages the package beside the managed AppImage and waits for the player
to exit. Then the new build has its first start at once, in the same way: with a note, one try at a time, and
the link that moves when its window is open. Otherwise the build before is opened again. It is also the way
to a build that was refused or that you went back from.

`.appimage.lock` says that a player is open. Each player holds it for itself, and nothing that it starts or
leaves behind does. Builds before this one left it to the process that mounts the AppImage, which can outlive
the player. When only such leftovers hold it, an update goes in all the same. The updater does not end them,
and it keeps a build whose files they still have mounted.

For a manual update with the player closed, run `ok-player --update beta` or
`ok-player --update stable`. Both routes share the install lock and verify the
selected manifest's OpenPGP signature, provenance, AppImage signature, size, and
SHA-256. The manifest signature is stored at a key derived from the manifest's
SHA-256 so a publication interruption leaves the previous pointer verifiable.
Only newer builds are installed. Settings and history carry forward across builds.

The managed `OK-Player.AppImage` link identifies the installed build. For a manual
rollback, close the player and point the link at the previous executable under
`builds/<number>/`. The build that you left does not go in again until you choose
**Install & Relaunch**.

## YouTube and other web pages

The AppImage bundles neither `yt-dlp` nor Deno. At launch the player installs its own
copies from the official [yt-dlp](https://github.com/yt-dlp/yt-dlp/releases) and
[Deno](https://github.com/denoland/deno/releases) releases into
`$XDG_DATA_HOME/ok-player/tools/`, verifies each against the release's published SHA-256,
and checks for new releases once a day. The player's copy is preferred over a `yt-dlp` on
`PATH`. On a fresh profile, **Open URL** accepts a page while the first copies download and
starts the page once they are in place, for at most three minutes. If the download fails,
it reports that `yt-dlp` is missing.

`OKP_MANAGED_TOOLS=off` keeps discovery on `PATH` only. `OKP_MANAGED_TOOLS_SOURCE=<folder>`
installs from a local folder laid out like a release (`SHA2-256SUMS` and `yt-dlp_linux`,
`deno-x86_64-unknown-linux-gnu.zip` and its `.sha256sum`), for offline QA.

## Release workflow

Dispatch **Linux AppImage** on canonical Forgejo `main`. `beta` builds the exact first-parent
`main` SHA and publishes it after a headless playback check. `archive` runs the same checks and
publishes the immutable files for a pinned revision. Specify the archived build number with
`stable` to promote its verified bytes. The build number is the commit's first-parent height,
so an archived revision keeps the same version across retries and channel promotion.

The build job hands off its AppImage, source SHA, SHA-256 and playback evidence to a separate
publisher job on the protected branch. Configure `R2_ENDPOINT`, `R2_ACCESS_KEY_ID`,
`R2_SECRET_ACCESS_KEY`, `OKP_GPG_PRIVATE_KEY` and `OKP_GPG_PASSPHRASE` for that job. The publisher
uploads immutable artifacts to `https://updates.befeast.com/ok-player/linux/builds/<number>/`.
The signed channel descriptions are at
[Beta](https://updates.befeast.com/ok-player/linux/beta/latest.json) and
[Stable](https://updates.befeast.com/ok-player/linux/stable/latest.json). Each description names
the exact versioned AppImage and its source, size and SHA-256.

## Release gate

### Ubuntu handoff checklist

Before sharing **any Linux AppImage or download link**, including a private preview,
record a pass for the exact file's SHA-256. Repeat the check after any rebuild or
repack. Keep the file and link on hold if any step fails or cannot be verified.

- [ ] Start a clean Ubuntu 24.04 desktop VM with a fresh user profile. Verify that
      the system has no `yt-dlp`, Deno or `libva` libraries (including
      `libva-wayland.so.2`). Save the environment and dependency checks.
- [ ] Launch the AppImage itself. Use **Open URL** in the player to open a public
      YouTube watch URL for a video with motion and sound. Record the URL and
      AppImage SHA-256.
- [ ] Confirm that the picture advances and audio plays from the player during the
      same interval. Save two distinct, time-stamped frames and evidence of audio
      output. A moving playback counter alone is insufficient.

The Debian container checks below run separately. They do not cover the live
YouTube playback failure reported on 2026-12-12 at 20:48.

### Debian release checks

Before a Beta or Stable move, run the whole Linux smoke set against the AppImage that will be
published, from a checkout of the AppImage's source SHA:

```sh
scripts/linux-appimage-release-gate.sh path/to/OK-Player-<version>-x86_64.AppImage path/to/new-evidence-dir
```

It needs Docker or Podman and takes about 10 minutes. Run it on a builder through the build
queue rather than on a desktop that is in use. The gate starts a clean Debian 13 container,
pinned by digest, and runs five steps:

1. **Libraries.** `ldd` of the player and of the bundled libmpv finds every library. This is
   checked twice: first with only the `Depends` of `scripts/package-linux-deb.sh` installed and
   nothing else, then with the test tools added. Debian's `mpv` and `libmpv` are never installed.
2. **Payload.** The AppImage has its type 2 magic. It carries `ok-player`, the bundled
   `libmpv.so.2`, `okp-updater` and the licence documents. Its `AppRun` is
   `rust/packaging/linux/AppRun`.
3. **Session smokes.** The CI Linux smokes run through the extracted AppImage's own `AppRun`.
   Open URL, replay cache and Save video give the player a `PATH` of one folder.
4. **Launch.** `scripts/smoke-linux-appimage.sh` runs the AppImage file itself ten times. It
   uses headless sway and its own D-Bus session. Every run must show MPRIS playback advancing
   and the video surface rendering new positions as it plays. One isolated failed run is
   retried once with its first-attempt reason and logs preserved in the evidence directory; a
   failed retry or a second distinct failed run fails the gate immediately. A paused run is
   the negative control and has to fail.
5. **Playback quality.** `scripts/smoke-linux-playback-quality.sh` plays a 60 fps clip with a
   1 kHz tone. Over 8 s the player must show at least 45 new frames a second with no gap over
   300 ms, and the sound it sends to a PulseAudio null sink must be that tone, on both channels
   and at its level all the time, without silence, clipping, or lost or repeated samples. A run with the
   sound muted and a run with the player stopped for a second are the negative controls and
   have to fail. The good run gets one second attempt, which the summary names.

Every step writes one line to `summary.txt` in the evidence directory. Each smoke also leaves its
log and artifacts there. The gate exits 0 only when every line passed. To change what it runs,
set these variables:

- `OKP_GATE_SMOKES`: the smoke names, separated by spaces;
- `OKP_GATE_LAUNCH_RUNS`: how many launch runs;
- `OKP_GATE_DEBIAN_IMAGE`: a different Debian 13 digest;
- `OKP_GATE_UBUNTU_IMAGE`: a different Ubuntu 24.04 digest;
- `OKP_GATE_DISTROS` selects the container checks to run. Leave it unset for `debian ubuntu`
  or supply one or both names separated by whitespace. An explicitly empty list is an error.

The Ubuntu 24.04 container check verifies standalone library resolution and non-shadowing on a
reduced desktop runtime (GTK4, libadwaita, Mesa, desktop audio and VA-API clients) without the
`.deb` dependency list or optional X11 extension packages (`libxpresent1`, `libxss1`, `libxv1`),
exercising both all three absent and `libxpresent1` alone absent (#1163).

A release verdict uses the defaults.

The container draws and decodes on the CPU, so it bounds stalls and not what a GPU reaches. To
check hardware decoding, run the quality smoke on a Linux machine with a VA-API GPU, sway and
PulseAudio:

```sh
OKP_QUALITY_GPU=required scripts/smoke-linux-playback-quality.sh path/to/OK-Player.AppImage path/to/new-evidence-dir
```

It adds a 3840x2160 60 fps HEVC Main10 clip that must be decoded by VA-API without copy-back (`vaapi`, not `vaapi-copy`) at 57 fps or more, with
no gap over 100 ms and at most 1.5 CPU cores. Without `required` this part says `SKIP` on a
machine whose GPU cannot decode the clip.

For #1090 investigation, run the launch smoke with
`OKP_SMOKE_MAX_MAIN_LOOP_GAP_MS=1000` to measure GTK poll gaps after surface warm-up.
Compare `main-loop.txt` to `presentation.jsonl`. A slow `state-poll` is inside the app callback.
A gap from `render-entry` to `render-return` includes the libmpv renderer, and the gap from
`render-return` to `after-paint` includes GSK and the compositor submission.
The bounds are opt-in because software rendering can stall on a CPU-constrained runner.
For the smoke's negative control, set `OKP_SMOKE_CONTROL=main-loop-block`. It must fail
on the poll gap after the GTK frame-clock hook runs.

## AppImage entry point

The AppImage's `AppRun` is `rust/packaging/linux/AppRun`, not the generic Velopack one.
`scripts/package-linux-velopack.sh` hands Velopack a finished `*.AppDir`. The entry point uses
shell built-ins only, so the player starts under any `PATH`, even one with no coreutils. It
finds the payload from `APPDIR`, which the AppImage runtime sets, or from its own path in an
extracted tree. It calls `readlink` only when it was started through a symlink.

The bundled engine links the JACK client (`libjack.so.0`) and the VA-API clients
(`libva.so.2`, `libva-drm.so.2`, `libva-x11.so.2`, `libva-wayland.so.2`), which belong to
the host. `scripts/collect-linux-appimage-host-fallbacks.sh` copies the builder's versions
into `usr/bin/host-fallback/<unit>/`: `jack`, `va` (libva, libva-drm and libva-x11, one
release because they share the driver loader) and `va-wayland`. At launch `AppRun` reads
the loader cache (`ldconfig -p`, or the standard library directories when `ldconfig` is
missing) and appends a unit to `LD_LIBRARY_PATH`, after any caller entries, only when the
host cannot resolve one of its SONAMEs. It exports the chosen units as
`OKP_APPIMAGE_HOST_FALLBACKS`, and the player logs them. A host copy therefore always
wins, and with it the host VA driver ABI (#809) (#1227).

`scripts/tests/appimage-apprun.Tests.sh` covers these cases.

## Historical packages

The Fedora RPM/COPR, Flatpak, GitHub Linux Release and Linux Candidate workflows are retired.
The old GNOME Wayland acceptance workflow is archived with them because it consumes GitHub
package runs. Existing GitHub Pages and APT feeds still serve historical installations. The
previous packaging scripts, workflow definitions and acceptance records remain in the tree.

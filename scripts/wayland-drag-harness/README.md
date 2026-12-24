# Wayland drag harness

Headless, human-free reproduction rig for Wayland window-drag defects
(#627: non-OSC drag SIGSEGVs the app on GNOME Wayland). It runs the player
under a real headless compositor, injects genuine pointer input through the
compositor, and captures a core dump + backtrace when the app dies. No X11
anywhere — the historical drag smokes force `GDK_BACKEND=x11` and therefore
cannot see this defect class at all.

## Modes

| Compositor | Input path | Notes |
|---|---|---|
| sway (headless) | `vptr.py` — zwlr_virtual_pointer_v1 | cancels interactive moves immediately (`player-window-move-cancel` right after begin); covers the refused-grab path only |
| mutter --headless | `mptr.py` — org.gnome.Mutter.RemoteDesktop | grants real interactive moves (begin → end, no cancel) — the same grab machinery as a live GNOME session |
| gnome-shell --headless | `mptr.py` | full shell, closest to a user session |

`setscales.py` applies the known crashing operator layout via
org.gnome.Mutter.DisplayConfig: primary 3840x2160 @ scale 2.0 at (0,0) plus
1920x1080 @ ~1.67 at logical (1920,432), with `scale-monitor-framebuffer`
enabled through a keyfile GSettings backend (no dconf pollution).

## Anatomy

Everything lives under a repro root (default `/tmp/okp-drag-repro`) with a
private `XDG_RUNTIME_DIR` (`<root>/xdg`, mode 700) and a private session bus
(`dbus-daemon --session --address=unix:path=<root>/bus --fork`), so nothing
touches the host's real session. Long-lived processes run as transient user
units so they survive SSH disconnects and get `LimitCORE=infinity`:

```sh
# compositor (pick one)
systemd-run --user --unit okp-shell \
  -p Environment=XDG_RUNTIME_DIR=<root>/xdg \
  -p Environment=HOME=<root>/home \
  -p Environment=XDG_CONFIG_HOME=<root>/home/.config \
  -p Environment=GSETTINGS_BACKEND=keyfile \
  -p Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=<root>/bus \
  /usr/bin/gnome-shell --headless --wayland-display okp-wl \
    --virtual-monitor 3840x2160 --virtual-monitor 1920x1080

python3 setscales.py            # apply the operator scale layout

# app under test (packaged build preferred — it carries the bundled libmpv)
systemd-run --user --unit okp-app -p LimitCORE=infinity \
  -p WorkingDirectory=<root> \
  -p Environment=XDG_RUNTIME_DIR=<root>/xdg \
  -p Environment=WAYLAND_DISPLAY=okp-wl \
  -p Environment=GDK_BACKEND=wayland \
  -p Environment=OKP_DEBUG_INTERACTIONS=1 \
  -p Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=<root>/bus \
  /usr/bin/ok-player <root>/long.mkv

./drag-hammer.sh 40             # varied drags (sway mode; use the -mutter sed
                                #  in drag-cross.sh header for mutter mode)
./drag-cross.sh 20              # cross-monitor drags on the scaled layout
```

Success criterion for a repro: unit leaves `active`, journal shows the last
`interaction: player-window-move-begin` with nothing after it, and a `core*`
file appears in the repro root (`gdb -batch -ex bt /usr/bin/ok-player core*`).

Media fixture: any long clip; `ffmpeg -f lavfi -i testsrc2=size=1920x1080:rate=30
-f lavfi -i sine -t 1800 -c:v libx264 -preset ultrafast -crf 30 -c:a aac long.mkv`.
The drag must happen over *playing* video — a held last frame exercises less of
the render path.

## Aiming at the window (#690)

No Wayland client may ask where another window is, and the shells refuse window
introspection to unprivileged callers, so a harness that guesses coordinates
misses the player and reports a round it never delivered. The app answers this
itself: with `OKP_DEBUG_INTERACTIONS=1` it emits one `interaction: geometry`
record whenever its geometry changes — the toplevel, the video plane, each piece
of chrome, and `part=drag-target`, the largest part of the video plane no
interactive chrome covers, which is where a non-OSC drag has to start.

Coordinates are logical pixels. `local-*` is window-relative and always present;
`x`/`y`/`center-*` are global and present only when the origin is knowable
(fullscreen: the monitor origin). `scale`, `monitor-*` and `desktop-*` carry
what is needed to convert into whatever space the injector moves in.

`aim.py` reads that record and drives ydotool:

```sh
./aim.py --log <app-stderr> show        # newest record + last pointer sample
./aim.py --log <app-stderr> click       # aim at drag-target and press once
```

A windowed toplevel has no knowable origin, so `aim.py` resolves it the way the
record is designed for: inject at known global points, read back the
window-local coordinates the app reports for them (`part=pointer`), and fit the
translation and scale. Turn pointer acceleration off first
(`gsettings set org.gnome.desktop.peripherals.mouse accel-profile 'flat'`), or
no absolute injection is faithful — ydotool says so in its own `--help`.

## What this rig has already established (2026-07-27, #627)

> The reviewable QA record for this campaign (provenance, environments, result
> matrix, holds) is docs/qa-records/2026-07-27-issue-627.md; this section is the
> narrative summary.

The packaged candidate `0.11.0-beta.0.187` SIGSEGVs on the operator's live
GNOME Wayland session during a granted non-OSC drag. In this rig the crash did
**not** reproduce in any of these configurations (40-60 granted drags each,
playing video, release-on-second-monitor variants included):

- sway headless, source build, EGL video path (grab always refused — wrong path);
- bare mutter, source build, EGL path, granted moves, single monitor;
- bare mutter, source build, EGL path, dual monitor + operator scales;
- gnome-shell headless: WITHDRAWN - later delivery-verified runs show the
  headless shell never routes RemoteDesktop pointer injection to the app, so
  the rounds this bullet once claimed were never received (see the QA record).

CORRECTION (2026-07-27 evening): #662 was fixed the same day and the packaged
`native-wayland-dmabuf` configuration WAS exercised — 40 fresh-session granted
drags on the installed candidate `.193` (delivery verified per round via the
journal) survive under bare mutter with the operator scale layout and playing
video — however backend evidence (OKP_PRESENT_LOG) later showed those sessions ran on native-wayland-egl (headless hwdec stays off, so the dmabuf plane never activates silently); the campaigns eliminate the granted-move-over-EGL path only and the dmabuf plane remains the prime suspect. The remaining
untestable configuration is the full gnome-shell grab path: headless
gnome-shell (GNOME 48 and 49 alike) does not route RemoteDesktop pointer
injection to the app at all, while bare mutter routes it without ceremony —
working hypothesis: the shell only injects into sessions with an attached
ScreenCast stream, the way gnome-remote-desktop always pairs them.

Order of work: make headless gnome-shell deliver injected pointer input
(ScreenCast-attached RemoteDesktop session or equivalent) → rerun the
fresh-session campaign under the real shell → expect the SEGV with a core →
fix from the backtrace. See docs/qa-records/2026-07-27-issue-627.md for the
authoritative result matrix.

## Fit acceptance (#546) — fit-check.sh

`fit-check.sh` turns the dual-head spanning defect (#546: the window opens or
fits across both monitors instead of inside the current monitor's workarea)
into a headless, human-free acceptance check. It reuses this harness's
environment — gnome-shell headless with the two virtual monitors, the
`setscales.py` operator layout, a private `XDG_RUNTIME_DIR` and session bus —
but needs no pointer input: the evidence is the `window fit request:` record
the player emits under `OKP_DEBUG_WINDOW_FIT=1` from a live Wayland session
(rust/crates/okp-linux-gtk/src/window.rs) PLUS the compositor-applied frame
rect read back out of Mutter per round (`org.gnome.Shell.Eval`, unsafe mode
flipped by a throwaway extension installed into the run's private HOME - the
host session is never touched), since the request records alone say nothing
about what GTK/Mutter actually applied.

```sh
./fit-check.sh                        # build + 3 rounds x {16:9, 4K} fixtures
./fit-check.sh --rounds 5 --binary ../../rust/target/release/okp-linux-gtk \
  --root /var/tmp/okp-fit-check
```

Per round the source-built player is launched with one clip (ffmpeg lavfi
fixtures are generated when none are provided). Round 1 is the initial-map +
fit-to-media shape; later rounds relaunch against the same persisted HOME/XDG
state, which is the re-open/second-launch shape. Every fit record in every
round must satisfy, against the logical layout read back from DisplayConfig:

- `monitor_geometry` is exactly one logical monitor of the applied layout — a
  union fit betrays itself as a rectangle wider than either head;
- `workarea` lies inside that single monitor's geometry;
- the placed `window` lies entirely inside that workarea;
- `bounds_source=current-monitor`, and `window fit deferred: monitor workarea
  unavailable` never appears;
- the record's `video=` matches the fixture the matrix row claims (fixture
  pixel dimensions are also ffprobe-verified up front, so a mistyped
  `--clip-4k` cannot run the same 1080p input twice);
- the compositor-APPLIED frame rect (polled until stable across consecutive
  reads) is contained in a single monitor's workarea.

On Wayland the window keeps its top-left corner, so on a desktop that continues past the
monitor's right or bottom edge the player asks the compositor how far a window of the wanted
size would have to move, and shrinks the fit by what is missing (#781). The answer and the
settled size are in the `window fit room:` record, logged before the request.

Guardrails: `--rounds` below 3 is rejected (the acceptance contract requires
at least three launches per clip), and the recursive `--root` cleanup only
runs inside a directory the harness owns — system/shared roots are refused,
and any other pre-existing non-empty root must carry the `.okp-fit-check-root`
marker the script drops on first use.

Exit 0 prints the PASS summary; exit 1 is the #546 defect (a spanning or
uncontained fit, diagnosis printed per round); exit 2 is a harness fault,
including missing dependencies; exit 64 is a usage error (bad flag value,
unusable fixture or binary).
A launch that dies before logging any fit decision is not a fit verdict
(that is the #627 startup-crash class, out of scope here), so a round
relaunches up to twice — keeping the dead launch's log — before the run
becomes a harness fault.
App logs stay under `<root>/logs/fit-<clip>-<round>.log` as the geometry
evidence the issue asks for (x/y/w/h + monitor + workarea, 16:9 and 4K).
Every run ends by writing `<root>/logs/evidence.txt`, the full evidence set
to copy into a QA record: the fit logs, the compositor snapshots,
`layout.txt`, and the failed-launch `.attemptN` logs, so a #627-class launch
death stays auditable.

The applied layout must be exactly the operator layout (`1920x1080+0,0` and
`1152x648+1920,432`); `setscales.py` picks the nearest supported scales, so a
divergent layout is reported as a harness fault, with both layouts printed. A
fixture that ffmpeg cannot generate is a harness fault too, never exit 1. The
`--root` guard compares against the physical HOME, so a symlinked HOME cannot
be passed as a run root.

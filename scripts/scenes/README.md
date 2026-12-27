# Scenes

One harness for what the Linux player looks like. A **scene** is a `[[scene]]` row in
[`linux.toml`](linux.toml): a surface, a window size, a scale, media fixtures and the steps that
reach a state. For each row the harness starts the player on a private display and bus, walks the
steps, and judges two things apart from each other:

- **Exact claims** (a control inside the window, two rules on one baseline, planes that do not
  overlap) read the rectangles the player publishes under `OKP_DEBUG_INTERACTIONS`. They never
  read pixels.
- **The look** is one screenshot compared with `baselines/linux/<scene>.png`.

A failure names the scene and, when the look changed too, leaves `diff.png`: the baseline, this run, and the changed pixels
in red.

```
FAILED    osc-floor (14s): looks different from its baseline (412 pixels changed); see .../osc-floor/diff.png
```

## Commands

```sh
scripts/smoke-linux-scenes.sh                                 # every scene, debug build
scripts/smoke-linux-scenes.sh BINARY OUT_DIR osc-floor        # one scene
scripts/smoke-linux-scenes.sh --list
scripts/smoke-linux-scenes.sh --update                        # accept the new look
scripts/smoke-linux-scenes.sh --accept BINARY OUT_DIR         # the same, from finished screenshots
scripts/smoke-linux-scenes.sh --geometry-only                 # exact claims only
```

Exit codes: 0 passed, 1 a scene failed, 75 the machine was not ready twice in a
row for a scene, 127 a tool is missing.

## Accepting a new look

`--update` draws the scenes, replaces the baselines that differ, prints how many pixels changed in
each, and leaves the `diff.png` files to look at. Commit the images; the review is the image diff.
A scene whose exact claims fail is never accepted.

Text and shadows depend on the GTK version, so the baselines belong to one: the `[reference]`
table names it, and it is the one CI has. On another GTK the harness refuses to compare. There,
take the pictures CI drew: a failed «Linux smokes» job keeps them as the artifact `linux-scenes`.
Unpack it and run `--accept BINARY DIRECTORY`: the binary is not started, and only ImageMagick is
needed. A screenshot counts only with its `verdict.json`, which says that the exact claims held for
that very image; a run that was cut off or failed is refused. A move of CI to a new
GTK is one `--update` and the new `version` in `[reference]`.

## A new scene

Add a row, run `--update` for it, commit the row and the image. No script and no negative control:
`scripts/tests/linux-scenes.Tests.py` holds the harness's own.

| Key | Meaning |
|---|---|
| `name`, `about` | the name failures use, and one line for `--list` |
| `surface` | which window, from the `[surface.*]` tables |
| `screen`, `size`, `scale` | display, window size in logical pixels, `GDK_SCALE` |
| `fixtures`, `env`, `args` | what `[fixture.*]` prepares, and how the player starts; `{scene}` is the scene's own directory |
| `steps` | `open`, `call`, `key`, `click`, `pointer`, `resize` (0 keeps a side), `resize_to_floor`, `plane`, `log`, `until`, `settle`, `sleep`, `remember`, `check` |
| `pointer` | where the pointer rests for the screenshot; away from the window without it |
| `required`, `absent`, `inside` | planes on screen, not on screen, within the window's width |
| `apart` | planes of which no two may overlap |
| `expect` | Python expressions over `window`, `plane(name)`, `planes(glob, ...)`, `before(remembered)` |
| `grid` | cards of one width on one grid, as many side by side as fit |
| `log_absent`, `log_every`, `log_words_absent` | what the player says besides rectangles |
| `mask` | planes painted over, when what they show differs from run to run |
| `allowed_pixels` | how many pixels may differ, instead of the `[compare]` default |

Every scene draws with one font family and without animations. A picture must not depend on the
machine, the build, the clock or the output directory (a scene sees its files below `stage`, whatever
OUT_DIR is): prefer a still fixture or a preview hook (`OKP_ABOUT_PREVIEW`)
over a mask.

## In another project

`harness.py` knows nothing about this player. Take it with the two `run-linux-isolated-*` session
scripts and their helpers, and write a table: the binary, its environment, the record prefix, the
surfaces and the fixtures. The application has to publish lines of the form
`<prefix> part=<plane> seq=<n> x=.. y=.. w=.. h=..`, one record per change, `part=window` first.

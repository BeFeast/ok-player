# macOS developer preview

The first Apple Silicon shell is a small native AppKit window over the Rust session
(`okp-session`, through the JSON session ABI in [docs/session-abi.md](../docs/session-abi.md))
and the same libmpv engine as the Linux player. It opens local media through
**File → Open** and **File → Open Folder**, the Open button, a drop onto the window,
a file argument, Finder's Open With and the Dock icon (see [Opening files](#opening-files)).
The video fills the window and the transport controls float over it (see
[Transport controls](#transport-controls)); **Space** and their play button toggle
pause, and the menu bar and the single-key shortcuts run the player's commands (see
[Menu bar and keys](#menu-bar-and-keys)). Closing the window stops playback,
destroys the render context and then frees the session. A source that does not play
leaves a failure card over the video with Retry, Open another and Copy details, and
short notices such as the volume show as a toast (see
[Status and toasts](#status-and-toasts)).

The window runs its content under a transparent title bar, with the media title in
the strip along the top. Opening a file fits the window to the video on the screen
it is on: at most one video pixel per device pixel, centered, never below the
window's minimum size, with room for the control bar under the video so the video
view itself has the video's size. The session keeps the one fit each opened source
is owed and answers the `initial_window_fit` query with okp-core's frame, whichever
way the file was opened. While video shows, a resize keeps the video view at the
video's aspect (`windowWillResize(_:to:)`). **F**, **Control-Command-F** and a double click on
the video toggle native fullscreen; **Esc** leaves it. A single click on the video
toggles pause once the double-click interval has passed, so a double click never
pauses first. Pressing and dragging anywhere on the video moves the window, as on
Linux: a press that travels 6 points is a move, not a click, the controls keep their
own drags, and in fullscreen nothing moves (the Mini-Player moves itself the same
way). Settings and About open on the display the player window is on. In a normal window the native traffic lights, title and pin float
over the full-size content. They are always visible on Welcome and hide and show
with the transport controls during playback (`WindowChromeVisibility`).

The player returns to Welcome at the end of the queue or when the user closes
the media (Command-W or **File → Close Media**). **File → History…**
(Command-Y) opens the History window (see [Welcome and History](#welcome-and-history)).

The preview supports local files and online media. AppKit windows and controls
follow the system appearance in Auto, with a Light override in Settings. The app
needs macOS 14 or later on Apple Silicon. It is signed with a stable self-signed identity when one is configured (see
[Signing](#signing)); Developer ID signing, notarization and a DMG remain separate
distribution work. No global libmpv or package-manager installation is needed to run
the packaged app.

## Install a build on a Mac

Once the bridge token is configured, every pull request head and every main commit
that touches the Mac build gets an artifact on its Forgejo check run (see
[Forgejo pull request check](#forgejo-pull-request-check)), named
`macos-player-<commit SHA>`. Download it from a shell, not a browser: `curl` and
`ditto` set no quarantine flag, so Gatekeeper does not hold the app back and no
administrator rights are needed. `jq` ships with macOS 15; on macOS 14 copy the
artifact link from the run page instead.

```sh
api=https://<forgejo host>/api/v1/repos/BeFeast/ok-player
sha=<full commit SHA the check built>                       # or, for the main tip:
# sha="$(curl -fsS "$api/branches/main" | jq -r .commit.id)"
work="$(mktemp -d)"
url="$(curl -fsS "$api/actions/artifacts?name=macos-player-$sha" |
  jq -er '[.[] | select(.expired | not)][0].archive_download_url')"   # fails when there is none
curl -fsSL -o "$work/artifact.zip" "$url"
ditto -x -k "$work/artifact.zip" "$work/artifact"
(cd "$work/artifact" && shasum -a 256 -c SHA256SUMS.txt)   # must print: ok-player-macos-arm64.zip: OK
pkill -x ok-player || true                                  # quit a running build
rm -rf "$HOME/Applications/OK Player.app"                   # replace the previous build
mkdir -p "$HOME/Applications"
ditto -x -k "$work/artifact/ok-player-macos-arm64.zip" "$HOME/Applications"
open "$HOME/Applications/OK Player.app"
```

A main commit that changed nothing the Mac build reads has no build of its own. To
get one for the main tip, start the check by hand on `main` (any account with write
access, from the workflow's page in the Forgejo Actions tab or through the API below),
wait for the run to finish and download as above:

```sh
curl -fsS -X POST -H "Authorization: token $FORGEJO_TOKEN" -H 'Content-Type: application/json' \
  -d '{"ref":"main"}' "$api/actions/workflows/macos-pr-check.yml/dispatches"
```

To see which build is installed, read its version, `CFBundleVersion` and source
revision (the exact `git describe` it was built from):

```sh
for key in CFBundleShortVersionString CFBundleVersion OKPSourceRevision; do
  plutil -extract "$key" raw "$HOME/Applications/OK Player.app/Contents/Info.plist"
done
```

## Build and package layout

`scripts/build-macos-preview.sh` builds everything from a caller-supplied runtime
prefix (`OKP_MPV_PREFIX`), into an empty `OKP_MACOS_OUTPUT`, with an isolated
`CARGO_TARGET_DIR`:

1. It runs the Rust tests (`scripts/macos-unit-tests.sh`: okp-ffi, okp-session, okp-mpv
   and the library tests of okp-core) and builds the opt-in `live-mpv` dylib of okp-ffi.
2. It copies that dylib and the whole runtime dylib closure into a staging directory
   and rewrites install names and absolute references to `@rpath`.
3. It writes the document types okp-core generates
   from `media_formats` (`okp-macos-document-types`), then the Swift package's two
   generated inputs, both ignored by git:
   `Sources/COKPCore/okp_core.h` (the FFI header) and
   `Sources/OKPlayerShell/Generated/Palette.swift` (see [Colours](#colours)).
4. `swift build -c release` builds the `ok-player` executable and `swift test` runs
   the XCTest target against the staged dylibs.
5. It assembles `OK Player.app`: executable, dylibs, `Info.plist` stamped by
   `scripts/generate-macos-info-plist.py` with the version and the generated document
   types (checked with `plutil -lint`), `Resources/OKPlayer.icns` and the Welcome tile, licence, this
   README and the runtime provenance. Every rpath that points into a build machine is
   removed.
6. It signs every dylib, the executable and the bundle with one identity, records the
   designated requirement in `signing.txt`, and zips the app with its SHA-256.

The shell compiles beside the end of the player library, because it needs only the header
that the library's build generates first; it is linked when both are done.

`scripts/build-macos-preview.sh app` leaves out the tests of steps 1 and 4. The hosted
workflow does the same in four steps (`library`, `shell`, `updater`, `package`), and runs the
tests as stages of `scripts/macos-unit-tests.sh`.

On a Mac that somebody works on, run tests only through `scripts/guarded-test.py`:

```sh
scripts/guarded-test.py --seconds 300 -- swift test --package-path macos --filter SessionProtocolTests
scripts/guarded-test.py --seconds 900 -- scripts/macos-unit-tests.sh session
```

It ends a test with every program that came from it when the test takes too long, uses more than
2 GB of memory (`--memory-mb`; compilers do not count) or leaves less than 12 GiB on the disk, and
does not start below 20 GiB. It also refuses a `swift test` whose tests show a window, a transparent
one included: it names them, to leave out with `--skip` or to allow with `--windows`. It reads that
from `macos/Tests` and does not look into a script that starts tests. The hosted workflow does not
use it.

The Swift package (`Package.swift`, no Xcode project) has three targets:

| Target | What it is |
|---|---|
| `COKPCore` | System library module over the okp-ffi C ABI; links `libokp_ffi` |
| `OKPlayerShell` | The AppKit shell: window, session client, video layer, palette, launcher |
| `OKPlayer` | The thin `ok-player` executable; it only calls `PlayerLauncher.run()` |
| `OKPlayerShellTests` | XCTest target for `OKPlayerShell` |

## Bundle identity, version and icon

- **Bundle id** `uk.oklabs.ok-player`. It is final and must not change again: macOS
  keys privacy grants (Downloads, Desktop, network volumes, local network) on it.
- **Version.** `CFBundleShortVersionString` is `MAJOR.MINOR.PATCH` of the nearest
  `v<semver>` tag, without a prerelease suffix, because macOS reads three integers
  there. `CFBundleVersion` is the number of commits reachable from the build commit,
  then the CI run number (0 locally), so a newer build always has the higher value.
  A commit outside `origin/main` makes a **test build**: its number is one commit
  below the newest `main` commit it holds, with a second part above 1000000, so every beta
  made from `main` at that point or later is offered to it and no earlier one is. About, Settings → Updates and feedback reports
  name its base and the repairs it carries; the publisher refuses it. Updates and the
  chosen channel work as in any build. Fetch `origin/main` before building.
  The build needs the full history and tags; a shallow clone fails instead of
  stamping a wrong version.
- **Icon.** `Resources/OKPlayer.icns` and the Welcome tile use
  `brand/ok-player-mark.svg`, the blue frame-ticks and play artwork from the GTK
  About pane. The bundle icon puts the pale tile on Apple's icon grid with an
  824-unit body on a 1024-unit canvas. To regenerate both assets with librsvg,
  run from the repository root:

  ```sh
  python3 scripts/generate-macos-icon.py macos/Resources/OKPlayer.icns macos/Resources/WelcomeIcon.png
  ```

- `NSLocalNetworkUsageDescription` explains the local network prompt, and
  `NSBonjourServices` names the one service the app announces (see
  [Remote control](#remote-control)).
- **Document types.** `CFBundleDocumentTypes` (a Video and an Audio viewer at rank
  Default, then a Folder viewer for `public.folder` and a Playlist viewer for
  `public.m3u-playlist` at rank Alternate, so Finder offers the app for folders and
  M3U files without making it their default) and `UTImportedTypeDeclarations` (mkv,
  webm and the other extensions macOS declares no type for) come from okp-core at build
  time and replace both keys; the `Info.plist` template carries neither. After the
  build, the GitHub workflow registers the app with Launch Services and runs `ok-player
  --check-document-types`: every video, audio and playlist extension of the session's
  `open_formats` must have a type macOS declares that the Video, Audio or Playlist
  document type claims, by identifier or by conformance, and the Folder type must claim
  folders. Conformance to `public.movie` alone is not enough as a rule: macOS declares
  `.asf` as audiovisual content, which the Video document type claims by name.

## Signing

An ad-hoc signature is the binary's hash, so every ad-hoc build is a new app to macOS
and every privacy grant is asked for again after an install. A certificate gives
every build the same designated requirement,
`identifier "uk.oklabs.ok-player" and certificate leaf = H"<certificate SHA-1>"`,
so the grants carry over to the next build.

The GitHub-hosted workflow imports a self-signed code-signing certificate from two
repository secrets, `MACOS_SIGNING_P12_BASE64` and `MACOS_SIGNING_P12_PASSWORD`, into a
temporary keychain (`scripts/macos-signing-identity.sh`), signs with it and deletes the
keychain at the end. Without the secrets it signs ad hoc and says so in the job
summary. `security` reports the certificate as not trusted; that is expected for a
self-signed certificate and does not stop `codesign`.
`scripts/tests/macos-signing-identity.Tests.sh` runs in every macOS job: it makes a
throwaway certificate with the recipe below, signs two different builds through the
same script and requires one designated requirement for both, and different ones for
two ad-hoc builds.

Distribution builds use the original arm64 Keychain client in
`Helpers/okp-jellyfin-keychain.signed`. Its source is
[`Helpers/JellyfinKeychain.m`](Helpers/JellyfinKeychain.m), distributed under
the same GPL-3.0-or-later license as the app. The compiler and signing steps
for building from source with your own identity are in
[`build-macos-jellyfin-keychain.sh`](../scripts/build-macos-jellyfin-keychain.sh).
A rebuild can change the client identity and prevent access to saved logins.

The distribution package requires SHA-256
`05898083c2426cf969b90c9d0aee2d165fb9bd733802d284fb29b531f7c21455`,
CDHash `80aff669bff64444045f6bb0b7a82d029054a9be` and the exact requirement
`identifier "uk.oklabs.ok-player.jellyfin-keychain" and certificate leaf = H"c559d043379c4cb20ab2a1432b593e89aa7706a6"`.
Leave `OKP_MACOS_JELLYFIN_HELPER` unset to use the bundled input. Any explicit
override must pass the same checks. Plan a login migration before replacing it.

One-time setup, on any machine with OpenSSL and `gh` logged in to the mirror. The
certificate must stay the same for the life of the app, because replacing it changes
the designated requirement; keep `identity.p12` and its password in the team's secret
store as the master copy.

```sh
work="$(mktemp -d)" && cd "$work"
cat > cert.cnf <<'EOF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = OK Player self-signed code signing
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
subjectKeyIdentifier = hash
EOF
openssl req -x509 -newkey rsa:3072 -nodes -days 7300 -config cert.cnf -keyout key.pem -out cert.pem
password="$(openssl rand -hex 24)"
# The legacy algorithms are the ones macOS `security import` accepts.
openssl pkcs12 -export -inkey key.pem -in cert.pem -name "OK Player self-signed code signing" \
  -out identity.p12 -passout "pass:$password" -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1
base64 < identity.p12 | tr -d '\n' | gh secret set MACOS_SIGNING_P12_BASE64 -R BeFeast/ok-player
printf '%s' "$password" | gh secret set MACOS_SIGNING_P12_PASSWORD -R BeFeast/ok-player
openssl x509 -in cert.pem -noout -fingerprint -sha1   # the H"..." in the designated requirement
```

## Forgejo pull request check

`.forgejo/workflows/macos-pr-check.yml` gives every Forgejo pull request the check
**`macOS PR check / Apple Silicon app (GitHub-hosted) (pull_request)`**. It runs
`scripts/mac-ci-bridge.py`:

- `scope` diffs the pull request against its merge base; a renamed file counts under both names. When nothing the Mac build
  reads changed (the bridge's `MACOS_PATHS`: `macos/`, the macOS scripts, `brand/`,
  the Cargo manifest and lock file, okp-ffi, okp-session, okp-mpv, okp-core and their test
  fixtures, the synthetic Jellyfin, the public key the updater trusts, both
  workflow files and the actions that share out the work), the check passes at once.
- Otherwise `run` pushes the head commit to `mac-ci/pr-<number>-from-<base>` on the GitHub
  mirror. The base is the commit of Forgejo's `main` it stands on; the build tells a commit
  of `main` from a test build by it.
  That push starts `.github/workflows/macos-player-preview.yml`; no GitHub pull request
  is opened. The bridge waits up to 150 minutes when `MAC_CI_BRIDGE_RUNNER` is set (82 on the standard runner), prints the
  run link, fails unless the run's build job and aggregate job passed and its
  `ok-player-macos-arm64.zip` matches `SHA256SUMS.txt`, prints the failing job's log tail when it did not, and deletes the
  branch. Before it looks for the ZIP, the check summary names the cause of a failed
  run: a hosted runner allocation failure (a job that GitHub never gave a runner and
  that ran no step, with or without GitHub's arm64 capacity notice), the bridge
  deadline, a failed build, test or verification step, or a failed artifact upload
  after the build ran. The conclusion of the whole run does not decide: GitHub calls it
  failed when a helper Mac never came, although the others did its work, and the bridge
  cancels such a helper as soon as the aggregate job is done. When the build itself got no runner, the bridge has GitHub
  run the failed jobs again, up to five times while the time allows, and keeps the jobs that
  passed. Otherwise the check stays red until the same commit completes the build and
  every part of the verification in one run. Reading GitHub's notices needs **Checks** read
  access (a classic `repo` token has it); without them, the bridge infers the
  allocation failure from the job. The GitHub run's aggregate job names the same cause
  in its summary and log before it downloads any artifact, and skips the build receipt
  download when the build never got a runner. A newer push to the pull request cancels the
  superseded Forgejo job. The runner kills a cancelled job, so the bridge keeps a small process
  beside it, on the polling runner, that outlives the kill and cancels the GitHub run.
- The downloaded artifact is published again as `macos-player-<commit SHA>` on the
  Forgejo run. For a run that passed it is the build: the app, its checksum and signing
  notes, the window snapshots and the logs of the build and of the unit tests
  (`unit-tests/<stage>.log`). The evidence of every
  verification scenario stays on the GitHub run for 30 days. For a run that failed the
  whole evidence is published here.

The same job runs on every push to `main`, through the bridge branch `mac-ci/main`. It
compares the path set with the last commit of `main` that passed a Mac build, not with the
previous tip, so changes whose own build failed, was cancelled or never ran are still built. Main runs queue rather than cancel each other. Started by
hand (`workflow_dispatch`), it builds the tip of the chosen branch without the path
check, through `mac-ci/<branch>`.

One-time setup: store a GitHub token that can push to `BeFeast/ok-player`, including
workflow files, and read and cancel its Actions runs (a classic token with the `repo`
and `workflow` scopes, or a fine-grained one with **Contents**, **Workflows** and
**Actions** set to read and write) as the Forgejo repository Actions secret
`MAC_CI_GITHUB_TOKEN`. Without it nothing is built, and the check of a macOS-relevant
change is red and names the secret. A pull request from a fork gets no secrets, so its
check is red as well: after a review, a maintainer pushes its commits to a branch of this
repository, whose pull request is built. Every failed, cancelled or timed-out Mac run is
red too.

The bridge also runs by hand, for example before the secret exists, from a clone that
has the pull request's head commit. With `--forgejo-status` it posts the result as the
commit status `macOS PR check / manual bridge`:

```sh
MAC_CI_GITHUB_TOKEN="$(gh auth token)" FORGEJO_TOKEN=<forgejo token> \
  python3 scripts/mac-ci-bridge.py run --sha <head SHA> --ref mac-ci/pr-<number> \
  --download-dir "$(mktemp -d)" --forgejo-status --forgejo-api https://<forgejo host>/api/v1
```

The manual Forgejo `macOS player preview` workflow stays as an on-demand fallback on
the self-hosted Mac. It accepts an exact source SHA, a numeric-IP Forgejo endpoint and
an existing toolchain location, downloads the checksum-pinned ARM64 runtime and
H.264/AAC fixture from Forgejo generic packages, and runs the same build script.

## Appearance and UI verification

AppKit supplies the window background, text, separators, standard buttons and
system accent. SwiftUI uses the same colours on Welcome and History. The build
also generates `PaletteRole` from the light and dark sRGB pairs in
`brand/palette.json` for shared semantic colours, including links, status,
warnings and errors. A missing role fails the build. The generator is tested by
`scripts/tests/macos-palette.Tests.py` and each appearance by `PaletteTests`.

The transport and volume controls stay dark over video. Other floating panels
use the window appearance, including the command menu, Chapters, Up Next,
Lyrics and track pickers. Their material blends inside the window. A neutral
tint keeps text legible without altering the video surface. The backdrop is
excluded from hit testing. File and folder pickers, alerts, share destinations
and the sign-in page retain their system or provider controls.

In **Settings → Appearance**, Light and Dark set the window appearance
immediately. Auto follows macOS. The player preview uses the same setting.
**Subtitles** renders a sample using the confirmed position, size and style.
Long pages have a section menu that scrolls the current page without rebuilding
fields or losing unsaved edits. Search and keyboard navigation remain available.

Use the scenarios under `macos/verification` with the packaged app to check the
corresponding views. Run both appearances with the same fixture and a fresh
profile for each build. For visual comparisons keep the window size, playback
position, selected row and data identical. Inspect long titles, absent images,
empty states and the smallest supported sizes as well as populated views.
The tests in `OKPlayerShellTests` exercise mounted controls, keyboard focus,
button targets and command routing independently of the PNG captures.

The workflow uploads `ok-player-macos-arm64.zip`, source identity, SHA-256, version,
signing mode, compiler and test logs, dylib/rpath/signature inspection and smoke
output. With smoke enabled it also uploads `snapshots/window-light.png` and
`window-dark.png`: after the playback check the app renders its own window content in
each appearance, overriding only that window's appearance. `welcome-light.png` and
`welcome-dark.png` are the Welcome view on the seeded history, rendered by SwiftUI
before playback. The OpenGL video area is
not part of that render and stays empty. The app does not require
`DYLD_LIBRARY_PATH` or a fixed installation path.

The pinned runtime comes from media-kit/libmpv-darwin-build v0.7.2, containing
mpv 0.36 / FFmpeg 6 and ARM64 OpenGL, CoreAudio and VideoToolbox support. Its embedded
`provenance.json` records upstream source and archive hashes. This runtime has no
Lua or bundled yt-dlp, which is why the preview is scoped to local-file playback.

## GitHub-hosted build

`.github/workflows/macos-player-preview.yml` builds the app on a GitHub-hosted Apple
Silicon runner. It runs on demand, on GitHub pull requests that touch the bridge's
path set, and on pushes to `mac-ci/**` branches, which is how the Forgejo check starts
it. Pull requests build their head commit, not the merge preview. Its inputs come from
public sources, each pinned by SHA-256:

- The runtime is assembled from the upstream media-kit v0.7.2 release archive and the
  mpv 0.36.0 source archive (for the headers). Its `provenance.json` is regenerated from
  the dylibs and has to hash to the value of the Forgejo runtime package's copy. That
  file records every dylib's SHA-256, so a match means the app bundles the same dylibs.
- The H.264/AAC smoke fixture is generated on the runner with the static ffmpeg from
  the imageio-ffmpeg 0.8.1 wheel on PyPI: 12 seconds of a test pattern and a 440 Hz
  tone, 640x360 at 30 fps, H.264 High and AAC-LC 48 kHz mono.
- Rust is the version the Rust workspace job pins, installed with rustup; Swift and the
  SDK are the image's default Xcode.

After the build, the job fails if a bundled binary is not arm64,
loads a library from outside the app or keeps a build rpath, or if the signature does
not verify. The bounded smoke runs as in the Forgejo workflow, but the step also fails
unless the app wrote both window snapshots. The artifact carries the same files plus
the generated fixture's SHA-256.

The rest of the work is shared by every Mac of the run: the one that built the app and up to
three more, which are asked for once the build has its Mac and join when GitHub has them. When GitHub
refuses one, the next of the list asks again while the run goes on. There are
three parts of unit tests (Rust session and FFI, Rust core, Swift), and the scenarios and
negative controls are cut into twenty parts of about four minutes. Every Mac claims one part after another until none
is left (`.github/actions/claim-macos-part`). The Rust tests need no app, so a helper starts
with them; for the Swift tests it takes the player library out of the packaged app. A failed
unit test ends the run: no Mac starts another part. A Mac
that comes late finds nothing to do and ends. A claim is an artifact whose name can exist
only once in an attempt of the run. Only a claim that GitHub does not show for four minutes
is given up for lost, and the part is offered again; if both Macs then run it and one fails,
the run fails. Before the scenarios every Mac deletes the built
app, the runtime and the build tree, and verifies the packaged ZIP.
The aggregate job starts when the build Mac is done, waits only for parts a helper is still
running, and fails if any stage of the unit tests or any scenario has no result or a wrong one, or if the ZIP is not the one
this attempt built. It does not wait when the build job has failed. Rerunning the failed
jobs repeats the parts that have no passed result for the same archive or, for the Rust
tests, the same commit.

## Hosted scenario verification

`window-chrome`, `window-fullscreen`, `window-fit`, and `window-float` cover the
native title bar and player planes in Light and Dark. They exercise AppKit
file-open, video double-click and Escape, resize proposals for all four edges,
Close Media, and the Always on Top control. The chrome case checks the title's
alignment with the native traffic lights and that video reaches the top edge both
before and after auto-hide. The float case reads the
WindowServer order of two overlapping windows. Each case has a targeted
`--negative-control` and writes its layout and 2× PNG checkpoints. The standard
hosted preview runs all four cases, their negative controls, and `subtitle-lift`
against the same ZIP. In that job the verdicts are under `verify/<scenario>/`
and `verify/<scenario>-negative/`.

`welcome-return` plays a short, saturated clip and captures the populated Welcome
after natural EOF, Close Media and recovery through Open Another. Both themes
must show the canvas through the heading and footer, with no retained video at
the sampling points. Its negative control keeps the previous video layer visible.

From a checkout with the verifier, run:

```sh
scripts/verify-macos --list
scripts/verify-macos subtitle-lift
scripts/verify-macos subtitle-lift --sha <full-forgejo-sha> --output <empty-directory>
scripts/verify-macos subtitle-lift --sha <full-forgejo-sha> --negative-control
```

The default source is canonical Forgejo `main`. Publish the candidate to Forgejo
before verifying it. Choose a revision that includes the scenario and its
packaged AppKit verification mode. The command uses `MAC_CI_GITHUB_TOKEN` or the
active GitHub CLI credential with the bridge's workflow access. It prints the
GitHub Actions run URL and downloads its output to a new temporary directory or
the specified directory, including failed scenarios.

Open `verify/result.json` for the verdict, source and ZIP digests, fixture
provenance, both appearances and the checksums of their checkpoint PNGs.
`hosted-run.md` links the run and gives the build result. Exit 0 means a verified
pass, 1 means a completed scenario with a failed assertion, and 2 means a build,
environment, or evidence error. Each negative control uses the same source, fixture and actions as the positive
run. The verifier disconnects the tested behavior in its own process and checks
for the expected failures in both appearances. For `subtitle-lift`, this
disconnects the OSC's subtitle-clearance feedback so the scenario reports the
occluded cue.

`subtitle-lift` opens a synthetic H.264 clip with a two-line same-stem SRT through the
app's normal file-open path. It checks the engine-selected subtitle and exact
seek, OSC hit testing, the cue rectangle relative to the OSC, and the base
position after auto-hide in normal and fullscreen windows. Its 2× renderer reads glyphs on a controlled gray
fixture before the window chrome is composited. When the OSC hides or returns during the same cue,
the verifier allows up to 750 ms for the glyphs to move from their previous position. It checks the
first changed position in either direction, or the unchanged position on timeout. Each checkpoint
records the sampled heights in `glyph_bottom_samples_pixels`, measured from the bottom. The screenshot mode records
either a 2× WindowServer capture or a 2× render from the live libmpv context
composited with the app's laid-out chrome. The result records the physical
window's backing scale separately. The app-composite images use AppKit's
snapshot of the visual-effect view, whose compositor blur can differ on a
physical display.

On a suitable Apple Silicon workstation, the in-process half can rerun an
existing bundle without a build:

```sh
OKP_VERIFY_FFMPEG=<pinned-ffmpeg> scripts/verify subtitle-lift --zip <preview.zip> --output <empty-directory>
```

Use `--app` to test a bundle. With neither `--zip` nor `--app`, the command
uses the normal preview build and requires the pinned runtime in
`OKP_MPV_PREFIX`.

## Session and rendering

`SessionClient` owns the session handle. The session's event thread calls its
wakeup once per batch; the wakeup only hops to the main queue, which drains the
batch, decodes it with the `Codable` models in `SessionProtocol.swift` and applies
it to an `@Observable` `SessionStore`. Nothing polls. The XCTest target decodes and
re-encodes every golden document in `rust/crates/okp-session/fixtures`, so a
protocol change on either side fails the Mac build until both agree.

Video is drawn by `VideoLayer`, a `CAOpenGLLayer` with its own CGL context (3.2
core profile, a 16-bit float colour buffer when the GPU offers one) and its own
serial render queue. The render context is created with libmpv's advanced control:

1. libmpv's update callback schedules `okp_session_render_update` on the render
   queue. It never waits for the main thread, because libmpv may be waiting for
   the render thread while the main thread waits for libmpv.
2. Only when that update says a frame is due is the view's display link
   (`NSView.displayLink`) started.
3. The next tick draws on the render queue: `display()`, `CATransaction.flush()`,
   then `okp_session_render_report_swap`.

Ticks without a due frame pause the link again, so a paused or idle player draws
nothing and stops ticking. A resize redraws the current frame once; it never
creates another GL context. Nothing draws on the main thread.

## Transport controls

The transport controls (`Sources/OKPlayerShell/OSC/`) float at the bottom of the
video. The time labels flank a full-width seek bar above a centered transport
group. Volume and speed sit to its left, with tracks, chapters, capture and
window actions to the right. The overflow menu holds actions that do not fit.
The right-click menu provides a row of common commands and a searchable list.
Every string, fraction and rule the playback controls show comes from the
session's `transport` query (`docs/session-abi.md`, "Transport controls"), which
applies the core's time, buffered-range, chapter, volume and visibility rules; the
Swift side only turns input into commands and keeps the hide timer.

- **Scrubber:** a click or drag sends keyframe seeks while the pointer moves and
  one exact seek where it is released; the readout follows the drag position. It
  shows the buffered range and chapter ticks. It handles no keys: while it has
  keyboard focus, a key press goes on to the player window's shortcut table, as
  from the video (see [Menu bar and keys](#menu-bar-and-keys)). It gives keyboard
  focus back to the video as soon as the controls hide or the media can no
  longer be sought. If the file ends under a held
  press, the drag ends there: nothing seeks on release, and the next file shows
  its own playhead.
- **Time:** elapsed time and a trailing label that switches between remaining and
  total time on a click, in tabular digits.
- **Volume:** 0-130 % with mute. Mute follows the core and the Linux player: the
  button sends `toggle_mute`, which sets the level to 0 and, from 0, back to the
  last level above it, so a slider dragged to 0 % is unmuted by the same button,
  and scrolling or dragging up from 0 brings the sound back. Scrolling anywhere
  over the video sends `nudge_volume` steps: a wheel notch is one step however
  fast the wheel spins, trackpad points add up to steps (at most three per event),
  and the inertia after lifting the fingers changes nothing. M, Up/Down and the
  Audio menu's Mute and volume items run as the same `toggle_mute` and
  `nudge_volume`, so M unmutes what the button muted, and the menu's Mute check
  mark follows either.
- **Speed:** 0.5, 0.75, 1, 1.25, 1.5 and 2×, with the current speed checked.
- **Previous/next item:** send the session playlist's `previous` and `next`
  (`SessionPlaylist`), enabled while the playlist has two items or more.
- **Auto-hide:** while media plays, the controls and the cursor hide after the
  session's idle timeout (2.5 s) without pointer movement or a key press. The title
  bar's traffic lights, title and pin fade with them (`oscVisibilityChanged`). Paused or loading media
  keeps them up, and the pointer over them, an open menu or a scrubber drag holds
  them. Hidden controls take no clicks, and clicks outside the bar always reach the
  video.

## Opening files

Every way in goes through one router (`Sources/OKPlayerShell/Open/`): it asks the
session's `open_paths` query what the files do (`docs/session-abi.md`, "Opening
files") and sends the command the answer names. Which files are media, subtitles or
playlists is okp-core's rule; the shell has no extension list.

- **File → Open** (Command-O) takes several files, filtered to the media, subtitle and
  playlist types of the session's `open_formats`. **File → Open Folder** takes one
  or more folders.
- **Drop** files, folders or an `.m3u`/`.m3u8` anywhere on the window. While the drag
  is over the window an accent frame shows, only if the drop would open something:
  a document, an archive or anything else that is neither media, a playlist file nor
  a folder is refused, and dropped beside media it is left out. The router tells the
  session which paths are folders (from the file system, or from a URL that ends in
  a slash); the session decides the rest.
- **Open events**: `application(_:open:)` takes Finder's Open With, a double click
  on a file OK Player is the default app for, a drop on the Dock icon and files the
  app is launched with. Events that arrive while the app launches are held and opened
  together once the session exists.
- **File → Open** and **File → Open Folder** are the registry's `open-file` and
  `open-folder` commands, which this shell carries out (see Menu bar and keys). A drop
  that opens something brings the transport controls back, like a key press.

Several files, folders or a playlist file become one session playlist (`playlist`
`open`); one file plays with its folder as the playlist. A subtitle file dropped or
opened on its own while media plays or is paused is added to that media without
replacing it (`add_subtitle`). The drag receives the same accent frame as media.
Subtitle files selected together with media travel in the playlist open; the Rust
session waits for the first chosen file to load, then adds them in selection order,
each once. A replacement, close, failed load or superseded folder read discards those
pending subtitles, so they never carry over to another video.

An open that plays nothing says why in a toast (see Status and toasts), over playing
media and over the Welcome view alike: a selection the session plans nothing for, or
a folder or playlist file whose read finds nothing playable (the session's
`nothing_playable` error, which comes with its `Nothing playable was found` notice).
Neither is a failure: what plays goes on, the window keeps its title and the controls
keep following the session.

## Menu bar and keys

`Sources/OKPlayerShell/Menu/` builds the menu bar and handles the player window's keys
from the session's command registry and shortcut table (`docs/session-abi.md`,
"Command registry"). Swift keeps no player command's label, chord or enabled rule.

- **Menus:** App, File, Edit, View, Playback, Audio, Subtitles, Window and Help.
  `MenuBarLayout` only places registry ids among the standard macOS items; a command it
  does not place goes to the menu of its registry group. A command that neither the
  session nor this shell carries out is reported unavailable and left out. Each player
  item sends `performPlayerCommand:` through the responder chain; validating it queries
  the registry (once per menu opening and per session batch) for the label, the check
  mark and the enabled state.
- **Standard items:** About, Services, Hide, Hide Others, Show All, Quit, Open Recent,
  Close (Command-W), Undo, Redo, Cut, Copy, Paste, Delete, Select All, Minimize
  (Command-M), Zoom and Bring All to Front, with AppKit's own actions, so text fields get
  the Edit commands. The Window menu is AppKit's window list and the Help menu carries
  its menu search.
- **Key equivalents:** only Command chords of the registry become menu key equivalents
  (Command-O for Open file).
- **Single keys:** a key press no view took reaches the player window, which looks it up
  in the shortcut table and runs the registry command: Space, Left/Right (five seconds),
  Up/Down (volume), M, F, Escape in fullscreen, Page Up/Down, X and the rest of the table.
  A key that runs nothing now goes on to the window. Keys are named like the core's
  table; a layout whose characters are not ASCII uses the key in the same place on the
  US layout. Every key press, and every command a menu item runs, reveals the transport
  controls.
- **Playback speed:** press Shift+Period (`>`) to speed up or Shift+Comma (`<`) to
  slow down. Each press moves one step through the Playback menu choices
  (0.5×, 0.75×, 1×, 1.25×, 1.5×, 2×) and keeps a paused video paused. Period
  and Comma alone still step through frames. Settings → Shortcuts lets you
  change either binding. Existing custom shortcuts take precedence.
- **Held keys:** the session's `repeating_shortcuts` query lists the steps a held key
  repeats (seek, volume, frame, speed, subtitle delay, size and cues). Any other command runs
  once per physical press: AppKit's auto-repeats of a held Space, M or F are taken and
  run nothing, whether the video or the scrubber has keyboard focus.
- **Commands this shell carries out:** Open file, Open folder, Fullscreen and Escape
  fullscreen, Next and Previous item (the session playlist), the Playback speed submenu,
  Add Subtitle, the Audio track and Subtitles submenus (see Tracks and subtitles) and
  Chapters & Up Next (see Up Next). They are registered with `PlayerCommands` before
  the session starts and passed in the config's `shell_commands`. A
  `DynamicSubmenuProvider` fills a registry command's submenu each time it opens; the
  audio and subtitle track menus plug in there.

## Tracks and subtitles

`Sources/OKPlayerShell/Tracks/` adds two buttons at the front of the transport
controls' trailing group, Audio and Subtitles. Each opens a popover listing the
tracks with the labels the session's `tracks` query gives them (core
`track_label`: name, language, channels, codec, `External` for a file loaded beside the
media) and checks the one that plays; choosing one sends `select_track`. The
subtitle popover starts with Off and ends with **Add Subtitle File…** and the
delay and size rows, each with the session's readout and a step down and up.

- **Add Subtitle File…** and **S** open a file panel limited to subtitle files
  (`.srt`, `.ass`, `.ssa`, `.sub`, `.vtt`, `.idx`, `.sup`) while media is loaded;
  the file goes to the session as `add_subtitle` and becomes the subtitle track.
  A file the session refuses, or one libmpv cannot read (an `error` event with the
  request's id), shows "Could not load the subtitle file" as a toast and playback
  goes on; that error is not toasted again as the session's raw message.
- Same-stem subtitles beside the media load with it. For example,
  `movie.en.hi.srt` appears as `English (SDH) · SRT · External`.
- **Z** / **Shift+Z** move subtitles 50 ms later / earlier and **]** / **[** make them
  10 % larger / smaller (0.25-4). The keys come from the session's shortcut table,
  the session runs them, and the new value (`Subtitle delay: +50 ms`, `Subtitle size:
  110%`) shows as a toast, in the session's own wording for the delay. With a Cyrillic
  or Hebrew layout active, the key in the same place works.
- The track buttons and the popover's controls never take keyboard focus. While a
  popover is the key window, its content view hands every key but Escape to the
  player window, so Space pauses and Z or ] step the values it shows; when it
  closes, focus goes back to the video. The popover is rebuilt only when the
  session's `tracks` view changed, not on every playback batch.
- The menu bar's Audio and Subtitles menus host the same items as submenus of the
  registry's `audio-track` and `subtitles` rows: two `DynamicSubmenuProvider`s
  (`TrackSubmenu`) fill them from the `tracks` view each time they open. `add-subtitle`
  is registered with `PlayerCommands`, and S, Z, Shift+Z, `[` and `]` run through the
  shortcut table like every other key; after a delay or size step from a key or a menu
  item, the readout shows and an error against that request still goes to it.

## Up Next

The Up Next panel (`Sources/OKPlayerShell/UpNext/`) lists the session playlist
(`SessionStore.playlist`, from `playlist_changed`) on the right of the video, between
the title bar and the transport controls. The list names the playing file once, by
its marked row, and scrolls to that row when the panel opens and when another item
starts. A file without a list has a Now Playing card and Add files instead. The
Chapters tab shares the panel with Up Next. A row uses its available width for
the title and timestamp until a real frame arrives. Long titles wrap to two
lines and the full title remains available as a tooltip.

For YouTube chapters the open panel requests `chapter_frames` from the
session. If the resolver supplied a storyboard, the session fetches the
required sheets and publishes individual frames by chapter timestamp.
When Replay Cache finishes a download, the panel can decode frames from
the local file and replace the samples without reopening playback. A seek
always uses the chapter start, even when its preview skips an opening fade.
Text and timestamps remain usable when neither source is available. Private
Session suppresses online chapter previews. Changing the current chapter
preserves the scroll position when the new selection is already visible.

- **Show and hide:** the list button on the transport controls and the menu bar's
  **Playback → Chapters & Up Next** run the registry command `chapters-up-next`, which
  this shell registers with `PlayerCommands` (so its `shell_commands` list it). The
  panel opens when the registry enables the command (media is open) and the session
  answers `perform`. The button and the panel's close button close it at any time, the
  menu item while media is open. The menu item has no check mark yet: the registry
  does not know whether the panel is open.
- **Play an item:** a double click or Return on a row sends the playlist `jump`.
  The current item is not restarted.
- **Remove an item:** Delete, Forward Delete or **Remove from Up Next** in the row's
  context menu sends the playlist `remove`. The current item is never removed.
- **Keys:** while the list has keyboard focus, the arrow, Home, End and page keys move
  its selection and every other key goes to the video, so Space and F keep working.
  Hiding the panel gives focus back to the video. A scroll over the panel scrolls the
  list instead of changing the volume.

The queue also supports drag reordering, row actions, repeat, shuffle,
auto-advance and saving an M3U playlist.

## Welcome and History

`Sources/OKPlayerShell/History/` holds two SwiftUI islands over the session's watch
history (`docs/session-abi.md`, "Watch history"). The session picks, buckets,
searches and labels the entries with the core's rules; the views only ask, show the
answer and send commands. Both are asked again on the session's `history.changed`
and `history.private_session` events while they are on screen.

- **Welcome view.** Presented over the window's theme canvas while nothing is
  loaded, no folder is being read and no error is up. The content begins below
  the native titlebar controls. With an empty history the first-run view
  offers Open File and Open URL alongside a drop hint. Otherwise the
  `welcome_shelf` query supplies up to three
  entries. The newest has a large preview with its title and watch state below,
  with the other entries on the right. At 440 × 280 the leading caption moves
  onto its image so that all three entries still fit above both open actions.
  The History link stays in the heading, with recording status and Settings in
  the footer. Clicking a preview or its title
  opens it without a `resume_from`, so the session decides the position.
- **History.** The shelf's History link and **File → History…** (Command-Y)
  show History in place while idle. During playback the menu opens a separate
  window. Wide windows can switch between cover grids and a list. At narrow
  widths or short heights History uses the list automatically. Both views
  offer the same actions and day groups. History uses an
  `NSHostingController`. The registry has no command for it, so
  the menu bar places the history integration's own item after Open Recent
  (`StandardMenuItem.history`). It shows the `page` query: the search
  field (every change asks the session again), the private-session switch with its
  banner, the session's day groups and end line, and a loading, an error (with
  Retry), an empty and a no-match state. A click on a row resumes it; its menu and
  context menu hold Resume, Play from Start (`resume_from` 0), Remove from History
  (`history.remove`; a failed save is reported and the row stays) and Reveal in
  Finder (local files only). When the session could not read the history file it
  started with, a notice says so and names the copy it kept.

## Status and toasts

`Sources/OKPlayerShell/Status/` draws the states over the video and the toast. After
every drained batch, and right after it opens a source, `StatusLayer` asks the
session's `status_surface` query (`docs/session-abi.md`, "Status surface and
notices") what covers the video, and shows it:

- **Loading:** a spinner with `Opening <file name>` while a source opens.
- **Buffering:** a spinner with `Buffering 45%` while libmpv waits for its cache
  (the snapshot's `buffering`, with libmpv's `cache-buffering-state`).
- **Failure card:** the core's classification of a failed load (missing codec,
  renderer, anything else), with its title and message and the buttons Retry, Open
  another and Copy details. Retry opens the card's source again, Open another shows
  the open panel and Copy details puts the core's short detail (source and reason)
  on the pasteboard. The card stays until the next open or close. It replaces the
  alert sheet the preview showed; a failure of the shell itself shows the same card
  without buttons. A frame that did not render shows it until the next open the
  session accepts; no renderer, no session or an engine that quit keep it for good.

Only the card takes clicks: a click or double click anywhere else still reaches the
video. When the card hides or its buttons change while one of them has keyboard
focus (keyboard navigation on), the focus goes back to the video, so Space still
toggles pause. The toast is one line on a rounded pill near the top of the window, under the
title bar and clear of captions; it stays 1.7 seconds and a newer one replaces it. It
shows the session's `notice` events (volume, speed, subtitle delay, track changes,
relative seeks, "Resumed at", "Added to Up Next", "Plays next") and the message of
any error other than a load failure, a `nothing_playable` read (its notice says it)
or one a track request claims (the track readout says it). Any part of the shell
shows one with `StatusLayer.show(toast:)`: the track readouts and the open notices
do.

## System integration

`System/SystemIntegration.swift` connects the player to macOS. It is handed the
session snapshot after every drained batch and keeps no playback state of its own:

- **Now Playing.** `MPNowPlayingInfoCenter` gets the title (libmpv's media title,
  else the file name), duration, elapsed time, rate, media type, queue index and count,
  chapter count and the app icon as artwork, and `playbackState`, which is what makes
  the app the Now Playing app on macOS. It is written when the state changes and when
  the position moves more than 0.75 s away from where elapsed time and rate put it (a
  seek), not on every time update. An audio file counts as audio even when embedded
  cover art gives libmpv a video frame. Ended and idle sessions clear it.
- **Remote commands.** Play, pause, play/pause, stop, next and previous item, change
  position, skip ±10 s and change rate from `MPRemoteCommandCenter` become session
  commands (stop closes the file; rates are kept within 0.25-4). This covers the F7-F9
  media keys, Control Center and AirPods with no event tap, so no Accessibility or
  Input Monitoring permission. Next and previous send the session playlist's `next`
  and `previous` commands (`System/SessionPlaylist.swift`, over the playlist
  `SessionStore` keeps from `playlist_changed`), and are offered only while the
  playlist has two items or more: the session wraps at both ends.
- **Display sleep.** An `IOPMAssertionCreateWithName` assertion of type
  `kIOPMAssertionTypePreventUserIdleDisplaySleep` is held while video plays and
  released on pause, end, close, audio-only media and quit.
- **Recent documents.** Every local file that loads, including ones the session opens
  by itself, goes to `NSDocumentController.noteNewRecentDocumentURL`, except during a
  private session (the session's `history.private_session` event). File > Open
  Recent is rebuilt from that list each time it opens, and macOS lists the same files
  in the Dock menu.
- **Dock menu.** Play or Pause, Next and Previous, enabled from the snapshot and the
  playlist; Next and Previous step the session playlist.

## Remote control

A paired phone browses and controls the player through the small server that
okp-core embeds ([docs/remote-protocol.md](../docs/remote-protocol.md)). It is off
until **Settings → Integration → Remote Control** turns it on, and it stops during a
Private Session. `Remote/` holds the Mac side:

The Apple TV app compiles `RemoteProtocol`, `RemoteLink`, `RemoteControl`,
`RemoteAdvertiser`, `RemoteNetwork` and `RemoteArtworkFile` from this folder too, so
AppKit and the session's types stay out of those files.

- `RemoteLink` wraps the `okp_remote_*` C ABI
  (`rust/crates/okp-ffi/src/remote.rs`). Server threads read what the shell published
  last and only wake the main queue, which drains commands, plays and pairing codes.
- `RemoteControl` starts and stops the server with the shared `remote_control` setting,
  Private Session and quitting. Paired phones are kept in `remote/` beside
  `settings.json`; a second player process with the same profile says it is in use.
- `RemotePlayerApp` maps the session snapshot to the phone's state and sends commands
  along the media keys' routes, so an album that plays owns the transport. A Jellyfin
  choice goes through `JellyfinLibrary.play` with its title and history, the first
  version when there are several; a YouTube choice through the open-URL path.
- `RemoteNetwork` lists the addresses phones may use, without other people's VPNs. The
  server hangs up on a connection to any other address, so `RemoteNetworkWatch` updates
  the list on the system's own event, and App Nap is held off while the server runs.
- `RemoteAdvertiser` registers the server's own port as `_okplayer._tcp` with the
  system's Bonjour responder. Settings says so when macOS keeps the app off the local
  network; phones then need the address.
- Subscriptions use the YouTube sign-in only after **Use for Playback**; signing in for
  recovery alone does not extend to them. Search never uses the account.

Tests, the smoke and the hosted scenarios listen on `127.0.0.1` with a free port and
announce nothing. `RemotePlayerEndToEndTests` pairs a loopback phone with the real
player over the synthetic Jellyfin (`scripts/tests/serve-fake-jellyfin.py`), and the
`remote-control-settings` scenario does the same through the Settings card. That phone
(`Verification/LoopbackPhone.swift`) speaks pairing version 2: it checks the player's
certificate on every connection and pairs with the phone half of
`rust/crates/okp-pairing`, which `libokp_ffi.dylib` exports. It writes its signatures
itself, and on request it breaks a rule, so that the refusals are checked too.

## Verification boundary

The optional bounded smoke mode copies the deterministic local fixture twice into a
new folder, opens the first copy in a native window (the session lists the folder as a
two-item playlist) and checks, from the session's events and the video layer's
counters:

- no render calls while idle, before the file is open;
- while idle, the Welcome view shows the Continue watching shelf of the smoke's own
  seeded history (a new temporary directory, never the user's history, removed at
  exit): the fixture, finished so it plays from the start, then a stream left
  halfway. It captures the first-run, Continue watching and History views in light
  and dark, and the Welcome view is gone once the fixture plays. The card itself is not activated: the fixture opens
  through the open router (next item), and a card's open is covered by XCTest;
- the fixture, opened through `application(_:open:)` as Finder opens a file, reached
  the session through the open router as the playlist open of the fixture, which the
  session took, and is the playlist's current item; a subtitle beside it is planned
  onto it while it plays; the window takes file drops;
- the position and the render calls advance while playing;
- while playing, the system's Now Playing reports the fixture as playing video,
  IOKit lists the display-sleep assertion, and `MPRemoteCommandCenter` has play,
  pause, play/pause, stop, both skips (10 s), change position and change rate enabled
  (with the offered rates) and next and previous on, since the fixture plays from a
  folder that holds two copies of it; the pause is sent by running
  the handler registered with the center's pause command;
- while paused, the position holds and the render calls stay flat for two seconds,
  Now Playing reports the pause at rate 0 and the assertion is gone; the resume is sent
  through the handler registered with the center's play command;
- both advance again after resuming;
- after six window resizes during playback, Core Animation holds exactly one GL
  context (each `copyCGLContext` but one is balanced by `releaseCGLContext`) and
  has drawn into no context but the layer's own;
- every frame drawn reported a swap that reached libmpv: the count
  `okp_session_render_report_swap` returns equals the frames drawn;
- once playing, the window has the frame the fit gave it, the video view has the
  video's aspect after the fit and after a resize through the window's resize rule,
  and the video view fills the content;
- the transport controls stay up through the paused seconds, hide after the idle
  timeout once playback resumes without pointer activity, take the title bar's
  traffic lights with them, hand the scrubber's keyboard focus back to the video
  as they hide, and come back on activity with the session's time readout, so
  both playing snapshots show them;
- while playing, the menu bar has its nine menus with AppKit's window list and help
  menu, Play/Pause from the registry validates enabled through the responder chain, and
  a held Space's auto-repeat sent to the window toggles nothing, with the scrubber
  focused (it reaches the shortcut table) and with the video focused;
- F and Escape, sent as key events to the video view, enter native fullscreen and
  leave it again through the shortcut table's registry commands, and each press reaches
  the transport controls as activity;
- `]` sent to the window steps the subtitle size through the shortcut table and toasts
  the session's `110%` readout, which libmpv reports a few seconds later; a subtitle
  file that does not exist is added and its error shows in the readout while playback
  goes on; and a generated SRT file added during playback is the selected external
  subtitle track;
- the menu bar's Up Next command (`chapters-up-next` run through `PlayerCommands`)
  opens the panel, which lists both copies of the fixture with the first one current,
  so both window snapshots show it;
- before the fixture plays, opening a missing file shows the session's failure card
  with Retry and Open another and no alert sheet; Retry opens the file again and the
  card returns with the second load failure; the fixture then shows the loading
  indicator with its file name, and nothing covers the video while it plays;
- a volume nudge before the snapshots shows the session's notice as a toast in the
  top half of the window;
- closing the window during playback tears down in order (close, destroy the
  render context, free the session), after which the center has none of those
  commands enabled and no handler of the app's.

Its `OKP_SMOKE` line also reports those counts, the pixel format, the
volume and track count from the session snapshot, the time readout the controls
showed, and the fitted size, the video view's size after the fit and after the
resize, and the aspect. A second `OKP_SMOKE` line reports the
status steps and the toast's text. The failure card is captured as
`snapshots/status-light.png` and `status-dark.png`. The smoke also captures the Dock and Finder icons at 512px using AppKit as
`snapshots/dock-icon-512.png` and `snapshots/finder-icon-512.png`. The complete app is copied
to a new directory and launched with `DYLD_LIBRARY_PATH` unset. A separate 40-second
process deadline prevents a blocked render callback from keeping the job alive.

The ZIP is created before smoke execution and uploaded even when smoke fails.
Successful engine events and rendering calls are automated evidence; seeing the
image and hearing the sound on a physical Mac remain separate operator observations,
and so does the check that privacy grants survive an update with the stable identity.
The wider codec/display/audio acceptance matrix remains tracked in issue #348.

## ZIP updates

Open Settings → Updates to select Beta or Stable, check for a release, and
choose one of three update modes (okp-core `signed_update_state` owns all of them):

- **Background** (default): checks on launch, on activation and every 28–30
  minutes, at most once per five minutes across all three. A newer build is
  downloaded and verified in the background; Settings then shows "Update ready"
  with **Restart Now**. Closing the app installs it.
- **Ask**: the same checks; a newer build shows **Download Update**.
- **Off**: no automatic checks. **Check for Updates** still finds and offers a build.

**Restart Now** first asks the updater to check the signed channel again. Only
when the channel still points at exactly the staged build does the app quit and
the updater install it. If the build was replaced or withdrawn, the stage is
dropped and the app checks again. If the check cannot complete (offline), the
app stays open and keeps the stage. Quitting during a download cancels it.

An ordinary quit (⌘Q, the menu, the Dock, closing the window) installs a staged
build in every mode, also while Restart Now still asks the channel. The app does
not wait. When it has ended, the updater asks the signed channel once more and
has the new build prove that it starts: `ok-player --verify-update-starts=FOLDER`
runs from the staging folder, starts the engine with an empty profile there,
writes which build it is and ends before it becomes an app. Then the bundles are
exchanged, and nothing is opened. The next start is the new build.

The previous bundle stays in the staging folder until that start got as far as
Restart Now asks for: window, video layer, settings and history. If it does not
get there, by a crash or by a fault that only shows a message, the start after it
puts the previous build back and becomes it, in the same process, with a message.
That build is not installed at a quit again; Restart Now still tries it, and a
newer one is free again. When it cannot go back, it starts again as it is.
A force quit or a power loss during the first start counts as failed.

An app that still has the quarantine attribute of a download is not updated this
way: macOS could stop the new build at its first start, so there only Restart
Now, which goes back by itself, installs.
Nothing is installed when the channel changed or gave no answer, when the build
does not prove itself, when the player was opened again meanwhile, or when the
updater is not done a minute after it was told of the quit. The reason is one line in
the system log (`okp-updater`, "was not installed at quit"), and the next start
downloads again. A crash, a kill, log out, restart and shut down of the Mac
install nothing. A `.okp-update-*` folder that an interrupted updater leaves
behind is removed by the next start, unless something still uses it.

A newer build found while one is staged replaces the staged one. The earlier
"Automatic checks" switch carries over: on becomes Background, off becomes Off.
The Mac publication currently advances Beta. An absent Stable manifest is
reported as a check failure.

In-app installation is available for an identity-signed `~/Applications/OK Player.app`.
Install the updater-capable ZIP there once. Every other copy, including a build
signed ad hoc, shows "manual updates" and links to the verified download.
`scripts/build-macos-preview.sh` stamps `OKPUpdateSigningMode` from the identity
that signs the app and runs `scripts/check-macos-update-bundle.py` on the
finished ZIP; the Beta publisher refuses any ZIP that check would not pass as
self-signed. A build signed with the existing persistent
certificate keeps bundle identity `uk.oklabs.ok-player` and the designated
requirement covered by existing macOS access grants.

`scripts/swap-macos-build.py` puts a finished local build in place of the
installed one. It does not wait for a better moment: a closed player is replaced
at once and left closed. An open one is not touched unless `--user-agreed` says
that the person at the Mac agreed; then it is asked to quit, never forced, and
opened again. While it writes a clip or a video it is left alone in any case. The old version comes back when the new one does not start.
`--check` prints what it would decide now.

To publish Beta, dispatch **macOS PR check** on Forgejo main with
`beta_source` set to the exact first-parent main SHA. The bridge publishes the
verified GitHub-hosted ZIP for that revision. Routine preview builds leave the
feed unchanged. The files live under the macOS prefix in R2.

- `https://updates.befeast.com/ok-player/macos/beta/latest.json`
- `https://updates.befeast.com/ok-player/macos/stable/latest.json`
- `https://updates.befeast.com/ok-player/macos/builds/<build>/ok-player-macos-arm64.zip`

The updater verifies the detached signatures on the manifest and ZIP against
the bundled OK Player archive key. It checks provenance, size, and SHA-256,
then checks the bundle identifier, source, build, and code-signing requirement
before replacing the bundle. The replacement uses a same-volume atomic
directory exchange and preserves the installed quarantine attribute. If the
new process fails to confirm startup, the helper exchanges the old bundle
back. Previous immutable ZIPs also remain available for manual rollback.

Run `scripts/verify-macos updates-status --sha <Forgejo SHA>` on a published
source SHA. The scenario isolates the installation and update feed, changes the
candidate bundle build from N to N+1 and re-signs it, then records the staged
digest, quarantine attribute and relaunched process in light and dark. It
also checks refusal of a different signing certificate, rollback after the
candidate exits before startup confirmation. An ordinary quit has to install the
staged build without opening it. Two good starts have to keep that build; then its
first start is made to fail, and the second one has to go back. A crash installs
nothing. Add `--negative-control`
for the separate run with a corrupt manifest signature.

`scripts/tests/signed-updater-macos.Tests.py OKP_UPDATER` drives the updater
alone, with small programs in place of the player and no window. It needs gpg
and says "NOT RUN" without it. A local build goes on then; in the hosted check
it is a failure.

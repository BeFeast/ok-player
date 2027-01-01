# OK Player for Apple TV

This development alpha uses the desktop player's Rust Jellyfin client. It checks
the saved server and account and checks folder visibility before showing Home.
Move across **Continue Watching** and **Recently Added** with the Siri Remote.
Select opens details. Play/Pause starts the highlighted video directly.
**Libraries** opens the poster grid and the episodes of a season. **Load More**
requests the next page. The account menu offers **Refresh** and **Sign Out**.

## Play a video

Choose **Play** or **Resume** on the details page to open the full-screen player. Use the remote to pause,
resume or scrub. **Back** returns to the same folder. If the connection
fails, choose **Try Again** or **Back to Library**. Opening a folder never
starts playback.

AVKit receives a temporary loopback HLS URL for the selected video. The core
keeps the Jellyfin token and server URLs out of the player. The server needs to
allow remuxing or transcoding for the account and be able to process the source.
The transport bar has two lists side by side, **Subtitles** and **Audio Language** (a globe): show
the bar and press Up. The button with a wave is of tvOS and has only the loudness of the sound.
**Audio Language** has every sound of the file by language and title. The stream carries one of them, so
another one opens the stream again, at the same second and paused if it was. If it does not
open, the sound from before comes back and a note says so. Both choices are kept for the film
until the app ends, the account signs out, or a private session begins or ends.

**Subtitles** has Off and the text subtitles of a video, inside its file or beside it, and tells
full, SDH and forced ones apart.
The core turns them into WebVTT on the clock of the picture. The server may need a minute to
take the text out of a large film for the first time; the film goes on, a note says that the
subtitles are loading, and they appear by themselves. Subtitles that are pictures (PGS, VobSub)
cannot be shown, and the fonts and places of ASS are lost. A video without a track says so in
the same place of the transport bar.

Closing the video retires the URL and requests cleanup for that play session.
When the app leaves the screen or the Apple TV sleeps, the stream is given back. On
return the same video opens at the same place, paused. That lasts as long as tvOS keeps
the app in memory; after a new launch the library is shown.

The place in a film is kept on this Apple TV, by the same rules of the core as on an
iPhone: per account and file, not for a film that was seen to its end, and not in a private
session. **Resume** compares the time of the last viewing on this Apple TV
with Jellyfin's LastPlayedDate. The more recent viewing wins even if it is nearer the
beginning. After a rewind of more than two minutes, watch for three minutes before the
earlier position replaces the saved one.

**Sync playback progress** in the account menu lets Jellyfin hear of that place, so that the film goes on
there on another device. It is off until a user allows it, and each user has an answer of their own. The
server is told at a pause, at the stop, at the end and when the app leaves the screen. Each time the app
asks first what the server has. When another device has changed that since the film was opened, this
Apple TV says nothing more about it and keeps its own place, even if it was watched here later. What does not
get through waits in memory for the next report, the next film or the return of the app; when tvOS ends
the app before, the place stays on this Apple TV only. Films with several versions and short looks back are not told.

tvOS may empty the caches, the only place where an app can write files, so a
copy of the document is kept in the settings of the app and put back at the next launch. A
sign-out removes both.
The player skips optional Jellyfin Trickplay thumbnail playlists when opening
the video. This alpha does not
download media for offline use or play audio-only albums.

### Copied and encoded video

Starting with 0.1.0 (6), the server copies what an Apple TV 4K decodes into
fragmented MP4 instead of encoding it, which is what makes a film open quickly.
`okp-core/src/jellyfin/tv_format.rs` chooses from the `MediaStreams` of `PlaybackInfo`.

| Source | Request |
| --- | --- |
| 8-bit H.264 up to level 5.2, HEVC Main and Main 10 up to level 5.1, 4K | Copied |
| HDR10, HDR10+, HLG and the base layer of Dolby Vision 7 and 8 | Copied if the TV and its screen show HDR |
| AAC, AC-3 and E-AC-3 audio of a copied video | Copied |
| Other audio of a copied video | Stereo AAC |
| AV1, VC-1, MPEG-4, 10-bit H.264, interlaced or anamorphic video, Dolby Vision 5, HDR on an SDR screen | H.264 up to 1080p and stereo AAC, tone-mapped by the server |

If a copied stream fails before its first picture, or shows none within 20 seconds, the
app asks once for the encoded one. The stream opens at the resume point
(`EXT-X-START`), and the loopback proxy asks for the segment there before the MP4 header,
so the server starts ffmpeg once.

`App/VideoRunner.swift` plays the video, watches over it and gives its stream back. The iPhone app
compiles that file, `App/Connection.swift` and most of `Session/` from here (`ios/project.yml`).

## Phone Remote

Starting with 0.1.0 (5), a paired iPhone with OK Player Remote chooses films and
episodes and controls what plays here
([docs/remote-protocol.md](../docs/remote-protocol.md)). Open **Phone Remote** at the
top of the app and turn the switch on. It is off by default, and the server runs only
while the app is on screen. Pairing shows a code of six letters over the whole screen.

- A choice replaces what plays. **Resume** starts at the last place that the server or
  this Apple TV knows, and at the point of the phone's list if neither answers.
- The phone gets the same two lists, and what is on.
- There is no YouTube here, and the TV keeps its own volume. The app reports that in
  `capabilities`, and answers such a command with the unchanged state.
- tvOS lets an app write files only to its caches, which it may empty. A copy of the
  switch and the list of phones is therefore kept in the device-only Keychain.

`Session/TVRemote.swift` maps the session to the phone's state and commands, and the
host tests cover it. The server link, the controller, the announcement and the address
list are the Mac app's files: `project.yml` compiles them from
`macos/Sources/OKPlayerShell/Remote`, and `Session/RemoteProtocol.swift` is a link to
the one that the host tests need.

`tvos/build.sh simulator` builds for a tvOS Simulator, where the server stays on
loopback and is not announced. `tvos/verify-remote.py` then acts as Jellyfin and, through `rust/crates/okp-remote-check`, as the
phone. It makes an HEVC Main 10 or H.264 film and copies or encodes it with ffmpeg on
demand, like the server. `UITests` turns the switch on with the Siri Remote's buttons.

`tvos/UITests/verify-focus.py DEVICE` checks in a Simulator where the focus is after a page
has loaded: Load More, an opened and an empty folder, the way back, a failed page and a
viewer who goes elsewhere meanwhile. It starts its own server on loopback and takes about
four minutes. CI does not run it, nor any other test of `tvos/`.

`tvos/UITests/verify-lines.py DEVICE` chooses a track, lets the app sleep once and measures in a
picture of the screen that the line stands at the bottom again. Its film is black, so the line is
the only thing to see. It needs ffmpeg and takes about a minute and a half.
`tvos/UITests/verify-tracks.py DEVICE` chooses from both lists with the buttons of the Siri Remote.

## Build

Use Xcode with tvOS 17 or newer, XcodeGen, Python 3 and the workspace Rust
toolchain. The app links a static build of okp-ffi with no live-mpv feature.
The script also runs the host Swift tests and checks the compiled icon metadata.

```sh
rustup target add aarch64-apple-tvos
tvos/build.sh unsigned
```

For development signing, set `OKP_TV_TEAM_ID` and run `tvos/build.sh`.
Set `OKP_TV_UDID` to a hardware device ID if automatic development registration
is needed. `XCODEGEN` can point to the XcodeGen executable. The optional
`OKP_TV_SERVER_URL` only prefills an HTTPS address in the app, so leave it
unset for shareable builds. It must never include credentials or a query string.
The signed build and the unsigned check target physical Apple TV hardware.

```sh
xcrun devicectl device install app --device "$DEVICE" \
    tvos/.build-xcode/Build/Products/Release-appletvos/OKPlayerTV.app
```

The app icon uses three parallax layers generated from the checked-in OK Player
mark. Run `python3 tvos/generate-artwork.py` with librsvg and DejaVu Sans to
regenerate the icons and the two Top Shelf variants.

## Account setup

Quick Connect is available for interactive setup. HTTPS connections can be
remembered. A user can explicitly permit a private IPv4 address over HTTP for
one session. The portable core rejects redirects and does not persist HTTP
authorization.

For unattended setup, provision a dedicated revocable Jellyfin device grant
through an already trusted connection. Never use an admin API key or a grant
copied from another installation. Prepare a restricted JSON file outside the
checkout containing the following values.

| Key | Value |
| --- | --- |
| OKP_TV_SERVER_URL | Exact HTTPS base, including any port and path |
| OKP_TV_SERVER_ID | Server UUID returned by Jellyfin |
| OKP_TV_USER_ID | Authenticated user's UUID |
| OKP_TV_DEVICE_ID | Device UUID used to issue this specific grant |
| OKP_TV_ACCESS_TOKEN | Access token for that device |
| OKP_TV_PRIVATE_LIBRARIES | Optional array of library UUIDs to hide |
| OKP_TV_ROUTE_IP | Optional private IPv4 socket for the same HTTPS origin |

Use a paired device and install the signed app before transferring the file.
Do not place the file inside the app bundle, source archive, logs or evidence.

```sh
xcrun devicectl device copy to --device "$DEVICE" --domain-type appDataContainer \
    --domain-identifier com.befeast.okplayer.tv --source "$ENROLLMENT" \
    --destination Library/Caches/OKPlayerEnrollment.json
```

On the next cold launch the app stores the grant in the device-only Keychain
and removes the transferred file. The same fields can be supplied once via
the launch environment, with the private library array encoded as a JSON string.
Keep secrets out of shell history and process arguments. Remove the provisioning
source after a verified sign-in. The optional LAN socket retains TLS validation
for the original hostname and checks the server UUID. The core rechecks the
public identity before sending the token to the server, validates the account
with `/Users/Me` and reapplies library restrictions before browsing.

**Sign Out** clears the local grant and requests a server logout. Revoke the
device session on the server as well if the device was offline or misplaced.

## Local connectivity check

The alpha replaces `Library/Caches/OKPlayerConnectivity.json` on presentation
state changes. Inspect `launchUTC`, `recordedUTC` and the current `state` via
the paired device's app data container. On a successful cold launch, the
initial `source` is `enrollment` or `environment`. On a subsequent launch it
is `keychain`. Check that `authenticated` and `folderLoaded` are true and
`busy` and `failed` are false, then inspect the visible library and entry
counts. A request that returns no visible entries may still succeed. Sign-out
clears the session state.

The separate `playback` record contains the phase, approximate played seconds,
video readiness and, on failure, the playback stage and available numeric
error codes. The session records these changes during full-screen playback. A successful start should
show `hasVideo` and increasing `playedSeconds`. Seeking does not count as time
watched. `opening` tells how the video opened: `copied`, `retried` after a copy failed,
milliseconds from the choice to the stream address (`url`), to a ready player (`ready`)
and to the first picture (`picture`), and in `server` what the first `master`,
`playlist`, `init` and `segment` answers took. This diagnostic contains no server addresses, user or media names,
content identifiers, credentials or error messages.

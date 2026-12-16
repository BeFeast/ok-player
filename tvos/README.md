# OK Player for Apple TV

This development alpha exercises the same Jellyfin client as the desktop player.
It verifies a saved HTTPS server and account, loads the visible libraries in server
order and opens the first page automatically. Select another library, open folders
and albums, or choose **Load More** to test pagination. **Refresh** requests
fresh grants. Playback, changes to watch history and permanent media downloads
are outside the scope of this build.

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
clears the session state. This diagnostic contains no server addresses, user
or media names, content identifiers, credential material or error messages.

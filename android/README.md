# OK Player for Android TV

An early version that plays films and episodes from Jellyfin and takes commands from the
iPhone app OK Player Remote ([docs/remote-protocol.md](../docs/remote-protocol.md)). It uses
the desktop player's Rust core: the Jellyfin client, the rules about libraries and the server
for phones are the same code. The model is the [Apple TV app](../tvos/README.md).

## Use

1. Open **OK Player**, type the address of the Jellyfin server and choose **Quick Connect**.
   Enter the code in Jellyfin under your profile. A sign-in over HTTPS is kept, encrypted with
   a key from the Android Keystore. One over plain HTTP, allowed only at a private address,
   lasts until the app's process ends.
2. Choose a library and a film. Media3's controls answer to the TV remote. **Back** returns
   to the same row.
3. For the phone, open **Phone remote** at the top and turn it on. It is off by default.

## Phone remote

The server and its announcement live in a foreground service, so they answer while the app is
closed, and come back after a restart of the TV and after an update. Turning the switch off
ends the service. Pairing shows a code of six letters over the whole screen.

A choice on a paired phone, or a phone that asks to pair, brings the closed app to the front.
Android 10 and later allow that only with the permission **Display over other apps**, which the
user gives in Settings. Nothing is drawn over other apps. Without it the page says so, the phone
is told to open the app first, and a request to pair ends at once. Some TVs have no settings
screen for the permission; then only a computer with adb can give it:

```sh
adb shell appops set com.befeast.okplayer.tv SYSTEM_ALERT_WINDOW allow
adb shell cmd appops write-settings
```

The second line saves it at once. Android 14 otherwise does that within half an hour or at a
normal shutdown, and a TV that loses its power before then forgets the permission.

- Phones find the player as `<TV name> (OK Player)`. Android 14 does not announce a service
  whose name another one on the TV has, and the TV's own services use its plain name.
- There is no YouTube here, and the TV keeps its own volume. The app reports that in
  `capabilities`, and answers such a command with the unchanged state.
- Only private and overlay (100.64/10) addresses are offered. A VPN tunnel with another
  address and a mobile operator's network are not.
- The phones' signing keys and the key of the TV's certificate stay in the app's private,
  never backed up files.
- The app never turns a sleeping TV on.

## Playback

The core's loopback HLS stream for Apple TV serves here too, so Media3 never sees the server's
address or token. Direct Play would need a new reader for ranges.

Starting with 0.1.1 the server copies the film's own picture and sound where this TV plays
them, which opens a film sooner. For each video `TvFormats.kt` asks Android and Media3, and
`okp-core/src/jellyfin/tv_format.rs` chooses:

| What | Copied when |
| --- | --- |
| H.264 High, HEVC Main and Main 10 | a hardware decoder names the profile, level, size, picture rate and bitrate; a decoder in software counts up to 1280×720 at 30 pictures a second |
| HDR10, HDR10+, HLG, the base layer of Dolby Vision 7 and 8 | the screen shows HDR10, or HLG for HLG |
| AAC, AC-3, E-AC-3 | the TV decodes that many channels, or what is behind HDMI takes them |

A copy comes in MPEG-TS. ffmpeg's fragmented MP4, which Apple TV gets, starts a film slightly
before zero, and Media3 refuses that. Other sound of a copied film becomes stereo AAC. Any other film becomes H.264 up to 1080p with
stereo AAC. If a copied film fails, shows nothing for 20 seconds, or has a picture or sound that
Media3 leaves out without an error, the app asks once for the encoded one at the same place.

The stream opens at the resume point, and the server starts ffmpeg once for it. Playback is
not reported to Jellyfin, and there are no subtitles yet.

When the app leaves the screen, because somebody pressed Home or the TV went to sleep, the
decoder and the server's stream go back at once and nothing plays. The film keeps its place and
is there again, paused, when the app is back. Meanwhile a phone sees it as paused and can move
or stop it, and **play** brings the app to the front, with the permission above. The place is kept
in memory only: if Android ends the app's process, it is lost. **Back** closes a film for good.

## Changes

- **0.2.0** (7): the TV proves to a phone that it is the real one. A code has six letters, and the
  iPhone app must be one that pairs this way. Phones paired before keep working.
- **0.1.5** (6): a decoder that is slow to go no longer starts the film again behind the home
  screen. After the TV wakes, the film waits up to 15 seconds for the network.
- **0.1.4** (5): a film keeps its place while the TV sleeps or another app is in front.
- **0.1.3** (4): **Try again** goes on where the film stopped, the TV may sleep while a film is
  paused, and a phone's choice no longer opens in the background after somebody left the app.
- **0.1.2** (3): films with text subtitles start. They play without the subtitles.
- **0.1.1** (2): films are copied where the TV plays them, and open at the resume point. The
  player accepts only signed requests from a phone, so the iPhone app must be one that signs.
- **0.1.0** (1): the first version.

## Build

JDK 17, an Android SDK with platform 34 and build tools 34.0.0, an NDK (28 is tested) and the
workspace Rust toolchain:

```sh
rustup target add armv7-linux-androideabi i686-linux-android
export ANDROID_HOME=… ANDROID_NDK_HOME=…
android/build.sh debug     # unit tests, and packages for a TV emulator
android/build.sh release   # 32-bit ARM, which TV boxes run, also many with a 64-bit chip
```

`cpp/bridge.c` is the whole JNI layer over `okp-ffi`; it compiles against the generated header.
A release is signed when `OKP_ANDROID_KEYSTORE` and `OKP_ANDROID_KEYSTORE_PASS` name the
keystore and a file with its password. An update must have the same key.
`generate-artwork.py` recreates the banner and the icon.

## Check

`verify-remote.py` runs the whole way on a TV emulator: sign-in with the arrows, pairing, play
from a closed app with and without the permission, a killed app, transport, a copied film with a
text subtitle, one that fails and is tried again,
one that is left with sleep and with Home, one whose sound the TV cannot play, a reboot,
and the switch. After each part it looks for titles, addresses, codes and keys in the log. Every request of its phone is signed. The
steps on the TV are in `tvtest/`. The emulator's core is built with the feature
`loopback-fixtures`, which keeps a sign-in at the synthetic server; a release has it not.
With `--shipped` and a signed release it leaves the kill and the reboot out; that needs an image that runs
ARM code, such as Android TV 14 for x86.

```sh
# needs ffmpeg with libx264 and libx265
cargo build --manifest-path rust/Cargo.toml -p okp-remote-check   # the test phone
android/verify-remote.py --phone rust/target/debug/okp-remote-check \
    --serial emulator-5554 --pictures "$pictures" \
    --app android/app/build/outputs/apk/debug/app-debug.apk \
    --test android/tvtest/build/outputs/apk/debug/tvtest-debug.apk
```

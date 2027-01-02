# OK Player Remote

An iPhone app that finds the OK Players in the network, shows what one of them can play and starts it there. It watches on this iPhone, where the app itself plays films and episodes of a Jellyfin library, or controls a player. It starts at **Home**, which shows what the chosen one has to go on with. The contract with the player is [docs/remote-protocol.md](../docs/remote-protocol.md).

```
RemoteKit/   the logic: protocol models, HTTP and TLS over NWConnection, discovery, pairing, reconnecting (Swift package)
Tests/       its tests; FakePlayerTests runs the real transport against tools/fake-player.py
App/         the SwiftUI screens, and the player of this phone (Own*.swift, LockScreen.swift)
UITests/     the way between the phone's library and a player, in a Simulator
tools/       the fake player and the icon generator
```

## Build

Needs Xcode and [XcodeGen](https://github.com/yonaskolb/XcodeGen).

```sh
./build.sh library                           # the library from rust/crates/okp-ffi, for the tests okp-pairing; needs Rust
swift test                                   # the logic, on macOS
./build.sh simulator                         # Debug build for the simulator
OKP_IOS_TEAM_ID=<team> ./build.sh device     # tests, then a signed Release build
```

`OKP_IOS_BUILD=<number>` sets the build number. `OKP_IOS_SETUP=1` makes a setup build, see [Pairing without a finger on the screen](#pairing-without-a-finger-on-the-screen). Colours are generated from `brand/palette.json` on every build. The icon is checked in; `swift tools/make-icon.swift` draws it again from the brand mark.

`CheckPlayerTests` runs the phone against `okp-remote-check player`, which can also cheat. Build it with `cargo build -p okp-remote-check` in `rust/` and name the program in `OKP_REMOTE_CHECK`; otherwise these tests are skipped.

`UITests/verify-home.py DEVICE PROGRAM` goes from the library of the phone to a player and back in a Simulator, against a made-up server and the same test player.

`UITests/verify-subtitles.py DEVICE` plays a film with three subtitle tracks and reads the words of each in a picture of the screen.

CI builds neither this app nor the Apple TV app.

## Screens

- The tabs are always there: Home, Movies, TV Shows and Search, and YouTube when the player has it. A tab without a library shows the sign-in, the problem or the wait. Above its library Movies has the films that were begun, and TV Shows the episodes.
- **YouTube** plays on this phone itself, without an account: the core searches (`okp_web_video`), and YouTube's embedded player shows the video (`WebVideos.swift`). What was watched, its place and the hidden words stay on the phone. A chosen computer that plays YouTube can be picked at the top of the tab.
- **Home** has the title that was begun last in a picture as wide as the screen, with its Play button. Under it, on the same page, are Up next (the next episode, then what else was begun), Recently added and films like the last one that was watched, then every library without a tab. The core makes the rows (`jellyfin/remote/home.rs`), `HomeShelves` loads and arranges them, and `HomeRows` draws them. `HomeMemory` keeps the last ones for each player and account, in the caches of the app, so that the next start shows them at once; a private session keeps nothing. The large picture comes straight from the Jellyfin server, because a player passes on small covers only. An empty row is left out, and one that did not load says why. An older player has Continue Watching only. Without a player or a sign-in Home leads to it with one tap.
- **The page of a film** comes with a tap on its cover: what it is about, Play or Resume, and From the beginning. Only the large card of Home and a web video play at once.
- **Settings**, behind the gear on Home, has the players in the network and their pairing, this phone with its libraries, its server and the Private Session, and where its films play. Without a player it says what to open and where to turn remotes on, and the list fills by itself. An address is typed only as the last way, at the end of the list. The line above the tabs names what is chosen and leads there.
- **Send Feedback** is in the corner of every list and in Settings. A picture of the screen can show titles and addresses, so it goes along only when the viewer adds it, and the form shows everything else that is sent. The form uses the outbox of `okp-core`, as on macOS and Linux (`FeedbackClient.swift` is the Mac's file). A Debug build sends to a made-up tracker on the Mac with `-OKPFeedbackPort <port>`.

## This iPhone

`project.yml` compiles the session, the connection and the playback loop of the Apple TV app from `tvos/`, and `tvos/Tests` covers them, `PhoneTests.swift` for what only a phone does. The lists do not come from that session. The core answers the pages of `docs/remote-protocol.md` inside the app (`okp_jellyfin_library`), so the screens are those of any other player (`OwnCalls`, `PlayerCalls`).

- **Sign-in.** Quick Connect. The grant is in the Keychain of this phone only, and AVPlayer sees nothing but a loopback address.
- **Users.** Several people can sign in, each with a grant, libraries and places of their own (`TVUsers`). Home names the one who is in use and changes over with one tap. Nobody is signed out on the server by that. The name is the server's. The sign-in from before this version becomes the first user.
- **Libraries.** After the sign-in the viewer chooses which libraries this phone shows. Until then the app lists, searches and draws nothing. A library that comes to the server later stays hidden until it is chosen. Libraries for adults are never offered.
- **Places.** The core keeps them on the phone, outside its backup, and Jellyfin is not told. The later of the two places counts. A Private Session neither reads nor writes one, and the lock screen then says only "OK Player".
- **Formats.** `tv_format.rs` has a table for the iPhone. The server encodes what is not in it, AV1 and Dolby Vision 5 among them.
- **Locked screen and Picture in Picture.** A film that plays goes on: behind the locked screen with its sound, on the Home Screen in Picture in Picture. A film that is paused out of sight gives its stream back after 20 seconds, because nothing keeps a silent app running. Play, or coming back, opens it again at its place. `VideoPresence` tells a closed film from a floating one, and `TVWatch` tells one that plays out of sight from one that got stuck.
- **Subtitles.** The core serves the text subtitles of a film as for an Apple TV (`tvos/README.md`). The menu of the system player has one row for each language, so the player has a button of ours at the top with every track (`SubtitleButton`). It comes and goes with the buttons of AVKit, which tells about them only by `prefersStatusBarHidden`. A track that did not load says so and can be chosen again. The choice, Off too, comes back with the next stream of the film. The app says when they are loading, when they did not load, when a film has none, and when they are pictures, which cannot be shown.
- **Not yet:** the choice of the sound, AirPlay of the picture. The app says so about the sound when a film has more than one. After an episode the phone does not play the next one by itself. Home offers it.

## Pairing without a finger on the screen

A build made with `OKP_IOS_SETUP=1` can be paired from the computer that installed it. Other Release builds have none of this code. Nothing happens unless the environment of the launch asks for it, which a link or another app cannot set.

1. Start the app with `OKP_PAIR_ADDRESS=<address:port>`, for example with `xcrun devicectl device process launch --terminate-existing --environment-variables`. It asks the player for a code, as the screen does.
2. Wait for `waiting for the code` in `Library/Caches/RemoteSetup.txt`. Every line has the time, an id of this launch and the step.
3. Within 60 seconds copy the six letters that the player shows, without a line break, to `Library/Caches/PairCode.txt`. The app removes the file as it reads it, and one from before that line is not taken.
4. The last line is `paired`, `wrong code`, `no answer`, `no code in time` or `failed:` with the reason. There is one try for each launch. Neither the code nor the address is written down.

`OKP_PAIR_CHECK=play` or `pause`, with the address or without it, sends this one command to the chosen player and writes what it answers.

## Without a player

```sh
python3 tools/fake-player.py --advertise
```

It knows only version 1, which this app no longer pairs with. It listens on loopback, is announced on this Mac only, prints the pairing code and offers made-up films, series and videos. The film "Low Tide" always fails to open. `--help` lists the options, for example a source that needs a sign-in, or `--platform tvos`, which offers no volume and no full screen. For a check with a real phone add `--bind 0.0.0.0`, and stop it afterwards.

## Good to know

- Requests go over `NWConnection`, because App Transport Security blocks cleartext `URLSession` requests to the overlay range 100.64.0.0/10. Only public `https` pictures use `URLSession`.
- Pairing is version 2 only: six letters, OPAQUE from `rust/crates/okp-pairing` (`PairingKeys.swift`), inside TLS 1.3. The code and the key never leave the phone, and nothing the player says is shown before it has proven that it knows the code (`Pairing.swift`).
- The phone remembers the SHA-256 of the player's own certificate and checks it on every connection (`Transport.swift`). A request is signed after the handshake, for the certificate of that connection. With such a key there is never a signed request over plain HTTP; one unsigned `GET /v1/info` only chooses the words when the player is not found (`Finding.swift`).
- The key is stored before the last step of a pairing. If the reply is lost, the next connection asks the player whether it took the key.
- A token from an app of version 1 keeps working over plain HTTP. It is never sent, only signs, and one new pairing replaces it. A player that sends no `session` needs an update.
- A search that fails, is not allowed or finds nothing gives way to a new one (`Discovery.swift`), and a player that was closed while the app was away leaves the list.
- Of the addresses a player reports, only private and overlay IPv4 ones are remembered. Typed ones stay as they are.
- Volume and full screen are shown only if the player lists them in `capabilities`. A player that sends no list keeps both.
- **Seeking** on Now Playing: a finger anywhere from the picture down to the buttons moves the film sideways, and the higher it goes, the slower. The player gets one `seek`, when the finger is gone, and **Back to** returns for 30 seconds. The gesture is `App/SeekArea.swift`, its arithmetic `SeekPad`. Another way to seek replaces that one view and keeps `SeekDraft`.
- **Audio** and **Subtitles** on Now Playing are there only for a player with `tracks` in `capabilities`. They show what the player has on. A tap sends the id of the row and marks nothing by itself.
- **Skip intro** on Now Playing is there as long as an Apple TV with `skip_intro` in `capabilities` shows that button. **Episodes**, with every season of the show that plays, needs `episodes`. Previous and Next follow what the player says it can do.
- A Private Session stops the player's server, so the phone cannot tell it from a closed player. The message names both.
- Keys and tokens are in the Keychain of this phone only; players and addresses are in UserDefaults.

## Open OK Player on a sleeping Apple TV

On Apple TV turn on **Phone Remote** in OK Player. Pair the iPhone in Settings using the code on the TV. Both apps need access to the same Jellyfin film. On the iPhone create a shortcut called **OK TV** with **Wake Apple TV** and **Open App on Apple TV** (choose OK Player), both targeting the same TV. Check that the app appears in the picker before saving.

Choose **This iPhone** in Settings to browse its library, set **Play on** to the paired television and change the shortcut name only if needed. Tap a film. A reachable player skips Shortcuts. Otherwise the phone asks Shortcuts to open the app, accepts one return within 60 seconds, then looks for the paired player for up to 25 seconds plus any connection in progress. A cancelled or expired action does not start playback. If the phone app was terminated, choose the film again.

The shortcut receives no film information. The phone searches the TV's Jellyfin library for the title and requires the same item ID, then asks the TV to resume using its own and Jellyfin's viewing history. Long-press for Play from the beginning. A position saved only on the iPhone does not transfer. A private phone session does not offer this destination. The destination resets when the app restarts. The shortcut name is saved for that TV.

When the app is opened in the Wi-Fi network of the chosen TV and the TV does not answer, it says "Opening OK Player on" with the name, and after three seconds with **Cancel** it does so by itself (`AutoOpening.swift`). That happens once after the app was opened: not after a return from Shortcuts, a lost connection, Cancel or a failure, and not within ten minutes after any attempt. **Open automatically** in Settings turns it off. A shortcut that did not work is not tried by itself again for a day, or until the button has worked once or another build was installed. Whatever plays on the TV in another app is interrupted, because the phone cannot see it.

A service in the home network can do this without Shortcuts. It is set up by a link, which the viewer has to allow:

```
okplayerremote://opener?player=<id of the TV>&url=<https address, percent-encoded>&token=<token>
```

The phone sends `POST` to that address with `Authorization: Bearer <token>` and no body, and takes any 2xx within ten seconds as "order taken". It follows no redirect. The service comes first and the shortcut second, when the service refuses, is silent, or OK Player does not answer within 25 seconds after it. Only an answer of OK Player counts as success, for both. The address and the token are in the Keychain of this phone, and **Remove** in Settings or forgetting the TV deletes them. By itself the app goes to Shortcuts only after the button has led to an answer that way once. With a service set up the button keeps to this too and says that the service did not answer, so a shortcut is tried for the first time without one.

While the chosen TV does not answer, every tab has **Open on** with its name, and Settings has it beside each remembered TV. It opens the app without selecting a film. The phone connects by itself then and stays on the same tab. A phone can connect while the TV is still signing in. A temporary library refusal retries the search for up to 30 seconds, never Play. TV search returns at most 36 results. If a common episode title is missing, open the show on the TV and choose the episode there.

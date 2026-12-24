# OK Player Remote

An iPhone app that finds the OK Players in the network, shows what one of them can play and starts it there. The contract with the player is [docs/remote-protocol.md](../docs/remote-protocol.md).

```
RemoteKit/   the logic: protocol models, HTTP and TLS over NWConnection, discovery, pairing, reconnecting (Swift package)
Tests/       its tests; FakePlayerTests runs the real transport against tools/fake-player.py
App/         the SwiftUI screens
tools/       the fake player and the icon generator
```

## Build

Needs Xcode and [XcodeGen](https://github.com/yonaskolb/XcodeGen).

```sh
./build.sh library                           # the pairing library from rust/crates/okp-pairing; needs Rust
swift test                                   # the logic, on macOS
./build.sh simulator                         # Debug build for the simulator
OKP_IOS_TEAM_ID=<team> ./build.sh device     # tests, then a signed Release build
```

`OKP_IOS_BUILD=<number>` sets the build number. Colours are generated from `brand/palette.json` on every build. The icon is checked in; `swift tools/make-icon.swift` draws it again from the brand mark.

`CheckPlayerTests` runs the phone against `okp-remote-check player`, which can also cheat. Build it with `cargo build -p okp-remote-check` in `rust/` and name the program in `OKP_REMOTE_CHECK`; otherwise these tests are skipped.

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
- Of the addresses a player reports, only private and overlay IPv4 ones are remembered. Typed ones stay as they are.
- Volume and full screen are shown only if the player lists them in `capabilities`. A player that sends no list keeps both.
- A Private Session stops the player's server, so the phone cannot tell it from a closed player. The message names both.
- Keys and tokens are in the Keychain of this phone only; players and addresses are in UserDefaults.

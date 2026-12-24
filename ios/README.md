# OK Player Remote

An iPhone app that finds the OK Players in the network, shows what one of them can play and starts it there. The contract with the player is [docs/remote-protocol.md](../docs/remote-protocol.md).

```
RemoteKit/   the logic: protocol models, HTTP over NWConnection, discovery, pairing, reconnecting (Swift package)
Tests/       its tests; FakePlayerTests runs the real transport against tools/fake-player.py
App/         the SwiftUI screens
tools/       the fake player and the icon generator
```

## Build

Needs Xcode and [XcodeGen](https://github.com/yonaskolb/XcodeGen).

```sh
swift test                                   # the logic, on macOS
./build.sh simulator                         # Debug build for the simulator
OKP_IOS_TEAM_ID=<team> ./build.sh device     # tests, then a signed Release build
```

`OKP_IOS_BUILD=<number>` sets the build number. Colours are generated from `brand/palette.json` on every build. The icon is checked in; `swift tools/make-icon.swift` draws it again from the brand mark.

## Without a player

```sh
python3 tools/fake-player.py --advertise
```

It listens on loopback, is announced on this Mac only, prints the pairing code and offers made-up films, series and videos. The film "Low Tide" always fails to open. `--help` lists the options, for example a source that needs a sign-in, or `--platform tvos`, which offers no volume and no full screen. For a check with a real phone add `--bind 0.0.0.0`, and stop it afterwards.

## Good to know

- Requests go over `NWConnection`, because App Transport Security blocks cleartext `URLSession` requests to the overlay range 100.64.0.0/10. Only public `https` pictures use `URLSession`.
- The token never leaves the phone after pairing. The phone asks every known address who it is, and signs its requests to the one that answered with the expected player id (`Signer.swift`). A player that sends no `session` needs an update; there is no fallback to the token.
- Of the addresses a player reports, only private and overlay IPv4 ones are remembered. Typed ones stay as they are.
- Volume and full screen are shown only if the player lists them in `capabilities`. A player that sends no list keeps both.
- A Private Session stops the player's server, so the phone cannot tell it from a closed player. The message names both.
- Tokens are in the Keychain of this phone only; players and addresses are in UserDefaults.

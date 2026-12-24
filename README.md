# OK Player

**That shot. How far in?**

You remember the cliff. The spray. That split-second glance. OK Player saves your place, shows chapters in pictures and lets you step through a scene one frame at a time.

![OK Player on macOS: a film with the chapter list open, every marker shown as a picture with its time](docs/images/chapters.webp)

A free, open-source player for movies and music. It is built separately for **Linux**, **macOS** and **Windows**, in each system's own toolkit, on top of the [mpv](https://mpv.io) engine.

**[Install on Linux](#linux)** · **[Install on macOS](#macos)** · **[Install on Windows](#windows)**

> **This is a beta.** Linux gets new builds most often and has the most features. The public macOS build is a little behind it, and the public Windows build is well behind. [What works where](#what-works-where) has the details.

## A front-row seat with an editor's eye

### Where were we?

Your recent films sit on the shelf with a still and a progress bar. One glance brings it all back, and the film opens where you stopped. Turn on a private session and what you watch stays out of the history.

![The Continue watching shelf with stills, progress bars and time left](docs/images/continue-watching.webp)

### Find it by the picture

Chapters come as a frame, a title and a time. Hover over the timeline to see the moment before you jump. If the file has no chapters, OK Player on Linux and macOS adds evenly spaced markers and can look for the scene changes. Bookmark the shots you want to come back to.

### Play your favorite part. Just once more.

- **Between A and B.** Loop a few lines of dialogue to practice a language, or replay the footwork in a tricky dance step.
- **Frame by frame.** Step through a cut one frame at a time. Know the exact second? Jump straight there.
- **Keep the shot.** Take a screenshot with the subtitles or without them. On Linux and macOS, export a clip as MP4 or GIF.

### In your language

Switch between built-in subtitle tracks or load a separate file. Pick a size, position and style that you can read from the sofa, and fix the timing when it drifts. The subtitles move up when the controls appear.

![Subtitle settings with a live preview of size, position and style](docs/images/subtitles.webp)

### Give the ocean the whole screen

The next film is already in the queue. Close the list and the film has the window to itself. Playlists open and save as `.m3u`.

![The Up Next queue open over a film](docs/images/up-next.webp)

### Stay for the music

Play a song and the window becomes a compact music player with cover art and synced lyrics.

<img src="docs/images/lyrics.webp" alt="The compact music window with synced lyrics" width="300">

<sub>Screenshots: macOS beta, December 2026, with sample media. Linux and Windows look different, and newer builds have a new navigation bar.</sub>

## What works where

This table describes the builds you can download today, as of December 2026.

| | Linux | macOS | Windows |
|---|:---:|:---:|:---:|
| Public build | Beta, December 2026 | Beta, December 2026 | `0.11.0-beta.1`, July 2026 |
| Local video and music, resume, history | ✅ | ✅ | ✅ |
| Chapters with pictures, bookmarks | ✅ | ✅ | ✅ |
| A–B loop, frame step, jump to a time | ✅ | ✅ | ✅ |
| Subtitle styles and timing, screenshots, lyrics | ✅ | ✅ | ✅ |
| System media keys and controls | ✅ | ✅ | ✅ |
| Clip export to MP4 or GIF | ✅ | ✅ | 🚧 |
| YouTube links | ✅ | ✅ | 🚧 |
| Save an online video to a file | ✅ | ✅ | 🚧 |
| YouTube page: search, channels, Watch Later | ✅ | 🚧 | 🚧 |
| YouTube subscriptions with a sign-in | ✅ | 🚧 | – |
| [Jellyfin](https://jellyfin.org) library: films, series, music | ✅ | 🚧 | 🚧 |
| Updates inside the app | ✅ | ✅ | ✅ |

✅ in the public build · 🚧 being built or already in the source, not in a public build yet · – not started

YouTube playback uses [yt-dlp](https://github.com/yt-dlp/yt-dlp). When YouTube changes something, it can break until yt-dlp catches up. Making subtitles from the soundtrack and karaoke need a separate server that you run yourself.

**In the works:** an iPhone remote, and apps for Android TV and Apple TV. None of them can be downloaded yet.

## Install

Every build is a beta. There is no stable channel for Linux or macOS yet.

### Linux

For x86_64. The beta is tested on Debian 13 and Ubuntu 24.04. You need GTK 4, libadwaita, Python 3, GnuPG, `git` and `xdg-utils` from your distribution.

```bash
git clone --depth 1 https://github.com/BeFeast/ok-player.git
cd ok-player
./scripts/install-linux-appimage.sh beta
~/.local/bin/ok-player
```

This installs a signed AppImage for your user, without root, and adds OK Player to the application menu. The installer checks the signature. After that the player offers new builds itself in **Settings → Updates**.

The older `.deb`, APT, Flatpak and RPM packages no longer get updates. More in [Linux AppImage delivery](docs/linux-appimage.md).

### macOS

For Apple Silicon, macOS 14 or later. The app is not notarized by Apple, so a copy downloaded in a browser is blocked by Gatekeeper on first launch. Installing from Terminal avoids that:

```bash
base=https://updates.befeast.com
key=$(curl -fsSL "$base/ok-player/macos/beta/latest.json" | sed -E 's/.*"key":"([^"]+)".*/\1/')
curl -fL -o /tmp/ok-player.zip "$base/$key"
mkdir -p ~/Applications
ditto -x -k /tmp/ok-player.zip ~/Applications
open ~/Applications/"OK Player.app"
```

Keep the app in `~/Applications`: updates inside the app work only from there.

### Windows

For Windows 11. Download `OkPlayer-win-Setup.exe` from [release 0.11.0-beta.1](https://github.com/BeFeast/ok-player/releases/tag/v0.11.0-beta.1). It installs updates by itself.

Do not use the release that GitHub marks as "Latest": it is an older build.

## Under the hood

Each app is native: GTK 4 in Rust on Linux, AppKit in Swift on macOS, WinUI 3 in C# on Windows. No Electron. They share a Rust core for playback logic, history and playlists, and [libmpv](https://mpv.io) plays the files. Settings and history are plain JSON on your disk, with no database.

OK Player does not rip discs, record TV, edit video or run a media server. It plays things.

- [Linux AppImage delivery](docs/linux-appimage.md) and [Linux release acceptance](docs/linux-release-acceptance.md)
- [Building and testing the macOS app](macos/README.md)
- [Windows development VM](docs/windows-dev-vm.md)
- [Links that open the player: `ok-player://`](docs/ok-player-links.md) (Linux)
- [Product requirements](docs/OK-Player-PRD.md) (the original Windows spec)

Found a bug? [Open an issue](https://github.com/BeFeast/ok-player/issues), or use **Feedback** in the app on Linux and macOS.

## License

[GPL-3.0-or-later](LICENSE). OK Player bundles mpv and other open-source components, listed in [Third-party notices](THIRD-PARTY-NOTICES.md).

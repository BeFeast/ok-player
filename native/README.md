# native/ — bundled engine binaries (not committed)

OK Player links **libmpv** (the render API) and renders through **ANGLE** (OpenGL ES → D3D11).
These native binaries are **not** stored in git (they are large and have their own upstream
release cadence). They are fetched into this folder by `scripts/fetch-natives.ps1` and copied
to the build output by the `OkPlayer.Render` / `OkPlayer.App` projects.

```
native/
├─ libmpv/
│  ├─ libmpv-2.dll          # GPL build, x64  (the engine — ~115 MB)
│  ├─ libmpv.dll.a          # import lib (reference)
│  └─ include/mpv/*.h       # client.h, render.h, render_gl.h (P/Invoke reference)
├─ okp-ffi/
│  └─ okp_ffi.dll          # the shared Rust core, built from rust/crates/okp-ffi by scripts/build-windows-ffi.ps1
├─ ffmpeg/
│  └─ ffmpeg.exe           # pinned GPL win64 static build (~172 MB) — Save Video, Export Clip, subtitle sync
├─ yt-dlp/
│  └─ yt-dlp.exe           # pinned release (~23 MB) — resolves YouTube links
├─ deno/
│  └─ deno.exe             # pinned release (~96 MB) — JavaScript runtime yt-dlp needs for YouTube
└─ angle/                   # libEGL.dll, libGLESv2.dll, d3dcompiler_47.dll (provenance TBD — see render notes)
```

## Provenance

- **libmpv** — `mpv-dev-x86_64-*.7z` from <https://github.com/zhongfly/mpv-winbuild>.
  GPL build (full features), matching OK Player's GPL-3.0-or-later license. The build and the SHA-256 of the archive
  and of `libmpv-2.dll` are pinned in `scripts/fetch-libmpv.ps1`, which refuses any other file. Upstream keeps a build
  for 30 days, so the pin has to be renewed within that time.
- **ffmpeg** — `ffmpeg-n*-win64-gpl-*.zip` (static) from <https://github.com/FFmpeg-Builds/FFmpeg-Builds>. GPL build,
  matching OK Player's license. The build and the SHA-256 of the zip and of `ffmpeg.exe` are pinned in
  `scripts/fetch-ffmpeg.ps1`, which refuses any other file. Bundled by `OkPlayer.App` next to the exe; used for
  Save Video, Export Clip and subtitle sync. Only `ffmpeg.exe` is taken (not ffprobe/ffplay) — media inspection
  goes through libmpv.
- **yt-dlp** — `yt-dlp.exe` from <https://github.com/yt-dlp/yt-dlp/releases>. The version and its SHA-256 are
  pinned in `scripts/fetch-yt-dlp.ps1`, which refuses any other file. Bundled by `OkPlayer.App` next to the exe, as the
  copy to fall back to: the player keeps newer releases of yt-dlp and Deno in `%LOCALAPPDATA%\OkPlayer\tools`.
- **Deno** — `deno-x86_64-pc-windows-msvc.zip` from <https://github.com/denoland/deno/releases>. The version and
  the SHA-256 of the zip and of `deno.exe` are pinned in `scripts/fetch-deno.ps1`, which refuses any other file.
  Bundled by `OkPlayer.App` next to the exe.
- **ANGLE** — see the render pipeline notes; ANGLE ships with the Windows App SDK runtime and/or
  is supplied by the GL binding layer.

When distributing, add `THIRD-PARTY-NOTICES.md` (mpv/GPL + ANGLE notices) at the repo root.

## Linux native presentation

The Debian and AppImage lanes link system GTK and platform graphics libraries,
but package the pinned patched libmpv and its non-platform media-runtime closure
beside the executable. Candidate builds verify that every dynamic object stays
inside that private directory or resolves to a package declared by the Debian
metadata; hosted release preparation adds a mandatory clean foreign-distro
container check. On Wayland, video renders into a desynchronized `wl_subsurface` with its own EGL
window and swap boundary. The subsurface sits below the transparent GTK shell, so titlebar, OSC,
panels, popovers, subtitles rendered by libmpv, and input remain unchanged while video presentation
bypasses `GtkGLArea` and GSK composition. The shell supplies GDK's `wl_display*` to libmpv as
`MPV_RENDER_PARAM_WL_DISPLAY`, retaining the GDK display until the render context is freed for
direct VAAPI interop. X11 uses the compatibility `GtkGLArea` path; a Wayland A/B run can explicitly
select it with `OKP_VIDEO_BACKEND=gtk`. Standard and Mini-player chrome must both keep the GTK
parent transparent; the live Wayland presentation harness includes a native Mini-player row so an
opaque compact parent cannot silently cover a still-presenting child surface.

The Fedora RPM makes this boundary enforceable: its spec requires
`pkgconfig(mpv)`/`mpv-libs`, sets `OKP_REQUIRE_SYSTEM_MPV=1`, and installs no
libmpv or FFmpeg shared library. Broader codecs may be supplied by repositories
the user explicitly chooses, but package scriptlets never enable one.

#!/usr/bin/env pwsh
# Fetch the native binaries OK Player ships but does not commit (the public repo stays lean):
#   * libmpv-2.dll  -> native/libmpv/   (the playback engine; OkPlayer.Render / OkPlayer.App + integration tests;
#                                       pinned, see scripts/fetch-libmpv.ps1)
#   * ffmpeg.exe     -> native/ffmpeg/    (Save Video, Export Clip, subtitle sync; pinned, see scripts/fetch-ffmpeg.ps1)
#   * yt-dlp.exe     -> native/yt-dlp/    (YouTube links; pinned version and SHA-256, see scripts/fetch-yt-dlp.ps1)
#   * deno.exe       -> native/deno/      (JavaScript runtime for yt-dlp; pinned the same way, see scripts/fetch-deno.ps1)
# All are GPL builds, matching OK Player's GPL-3.0-or-later licence, except Deno (MIT). Idempotent: each is skipped when the pinned one is present.
#
#   pwsh ./scripts/fetch-natives.ps1
#
# Sources: GPL `mpv-dev-x86_64` from https://github.com/zhongfly/mpv-winbuild and the GPL `win64-gpl` build from
# https://github.com/FFmpeg-Builds/FFmpeg-Builds. See native/README.md and THIRD-PARTY-NOTICES.md.
param(
    # -Dest is the libmpv output folder (kept for backward compatibility with existing callers). ffmpeg,
    # yt-dlp and Deno are fetched into sibling `ffmpeg/`, `yt-dlp/` and `deno/` folders under the same `native/` root.
    [string]$Dest = (Join-Path $PSScriptRoot '..' 'native' 'libmpv')
)
$ErrorActionPreference = 'Stop'

# --- libmpv (GPL, x86_64) -> native/libmpv/libmpv-2.dll  (REQUIRED — a failed download or a wrong SHA-256 is fatal) ---
& (Join-Path $PSScriptRoot 'fetch-libmpv.ps1') -Dest $Dest

# --- ffmpeg (GPL, win64) -> native/ffmpeg/ffmpeg.exe  (REQUIRED — a failed download or a wrong SHA-256 is fatal) ---
& (Join-Path $PSScriptRoot 'fetch-ffmpeg.ps1') -Dest (Join-Path (Split-Path -Parent $Dest) 'ffmpeg')

# --- yt-dlp (win64) -> native/yt-dlp/yt-dlp.exe  (REQUIRED — a failed download or a wrong SHA-256 is fatal) ---
& (Join-Path $PSScriptRoot 'fetch-yt-dlp.ps1') -Dest (Join-Path (Split-Path -Parent $Dest) 'yt-dlp')

# --- Deno (win64) -> native/deno/deno.exe  (REQUIRED — a failed download or a wrong SHA-256 is fatal) ---
& (Join-Path $PSScriptRoot 'fetch-deno.ps1') -Dest (Join-Path (Split-Path -Parent $Dest) 'deno')

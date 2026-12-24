#requires -Version 7
<#
.SYNOPSIS
  Fetch the pinned yt-dlp.exe into native\yt-dlp\ and verify its SHA-256.
.DESCRIPTION
  OkPlayer.App.csproj copies the file next to OkPlayer.exe as the bundled fallback
  used until the player has a newer release of its own in
  %LOCALAPPDATA%\OkPlayer\tools\yt-dlp, and whenever that one does not run.

  This is the only place the version is pinned. To update it, change $Version
  and $Sha256 together; the digest is the yt-dlp.exe line of the release's
  SHA2-256SUMS. The player keeps its own copy of the latest release on every
  platform, checked against the same manifest; only Windows bundles one as well.

  A file that already has the pinned digest is kept without network access. Any
  other file is deleted first, so native\yt-dlp\ never holds an unverified or
  outdated executable, and a failed download or a wrong digest is an error.
  Both installer scripts call this one before they publish.
#>
param(
    [string]$Dest = (Join-Path $PSScriptRoot '..' 'native' 'yt-dlp'),
    [string]$Version = '2026.12.12',
    [string]$Sha256 = '4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6',
    # Overridden only by scripts/tests/fetch-yt-dlp.Tests.ps1.
    [string]$BaseUrl = 'https://github.com/yt-dlp/yt-dlp/releases/download'
)
$ErrorActionPreference = 'Stop'

$exe = Join-Path $Dest 'yt-dlp.exe'
if (Test-Path -LiteralPath $exe) {
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -eq $Sha256) {
        Write-Host "yt-dlp $Version already present: $exe"
        return
    }
    Write-Host "Replacing $exe, which is not yt-dlp $Version"
    Remove-Item -LiteralPath $exe -Force
}

New-Item -ItemType Directory -Force $Dest | Out-Null
$partial = Join-Path $Dest 'yt-dlp.exe.partial'
try {
    Write-Host "Downloading yt-dlp $Version..."
    Invoke-WebRequest "$BaseUrl/$Version/yt-dlp.exe" -OutFile $partial `
        -Headers @{ 'User-Agent' = 'okplayer-fetch-natives' } -MaximumRetryCount 3 -RetryIntervalSec 5
    $actual = (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Sha256) {
        throw "yt-dlp.exe $Version has SHA-256 $actual, expected $Sha256"
    }
    Move-Item -LiteralPath $partial -Destination $exe -Force
}
finally {
    Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
}
Write-Host "Done: $exe (SHA-256 verified)"

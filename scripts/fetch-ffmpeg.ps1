#requires -Version 7
<#
.SYNOPSIS
  Fetch the pinned ffmpeg.exe into native\ffmpeg\ and verify its SHA-256.
.DESCRIPTION
  OkPlayer.App.csproj copies the file next to OkPlayer.exe. Save Video, Export
  Clip and the subtitle auto-sync run it.

  This is the only place the build is pinned: the static GPL win64 build of an
  FFmpeg release branch from FFmpeg-Builds/FFmpeg-Builds. To update it, change $Tag,
  $Build, $ZipSha256 and $Sha256 together. Take the build of the last day of a
  month: upstream deletes the others after about two weeks, and its rolling
  "latest" is missing now and then. The digest of the zip is in the release's
  checksums.sha256; that of ffmpeg.exe has to be computed. Change the build named in
  THIRD-PARTY-NOTICES.md, "Obtaining the source", with them.

  A file that already has the pinned digest is kept without network access. Any
  other file is deleted first, so native\ffmpeg\ never holds an unverified or
  outdated executable, and a failed download or a wrong digest is an error.
  The archive is checked before it is opened. Both installer scripts call this
  one before they publish.

  -Verify checks a file that is somewhere else already, in a publish folder or an
  installed player, against the same digest. It downloads and changes nothing.
#>
param(
    [string]$Dest = (Join-Path $PSScriptRoot '..' 'native' 'ffmpeg'),
    [string]$Tag = 'autobuild-2026-11-30-12-45',
    [string]$Build = 'ffmpeg-n9.1-7-gb19b76de55-win64-gpl-9.1',
    [string]$ZipSha256 = '9eed0a1d7afe36f2ecb44c03104a545c62ef87cc017f7d862ea18bffe0204a14',
    [string]$Sha256 = '943fb4f3be0e00b59b266dcc29c9936334d8e562215a55019525e5ce42f1ae99',
    # Overridden only by scripts/tests/fetch-ffmpeg.Tests.ps1.
    [string]$BaseUrl = 'https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download',
    [string]$Verify
)
$ErrorActionPreference = 'Stop'

function Assert-Sha256 {
    param([string]$Path, [string]$Expected, [string]$Name)
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Expected) { throw "$Name has SHA-256 $actual, expected $Expected" }
}

if ($PSBoundParameters.ContainsKey('Verify')) {
    if (-not $Verify -or -not (Test-Path -LiteralPath $Verify -PathType Leaf)) { throw "There is no file to verify: '$Verify'" }
    Assert-Sha256 -Path $Verify -Expected $Sha256 -Name $Verify
    Write-Host "Verified: $Verify is ffmpeg.exe of $Build"
    return
}

$exe = Join-Path $Dest 'ffmpeg.exe'
if (Test-Path -LiteralPath $exe) {
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -eq $Sha256) {
        Write-Host "$Build already present: $exe"
        return
    }
    Write-Host "Replacing $exe, which is not from $Build"
    Remove-Item -LiteralPath $exe -Force
}

New-Item -ItemType Directory -Force $Dest | Out-Null
# The .NET zip calls below do not know PowerShell's current folder.
$folder = Convert-Path -LiteralPath $Dest
$archive = Join-Path $folder "$Build.zip.partial"
$partial = Join-Path $folder 'ffmpeg.exe.partial'
try {
    Write-Host "Downloading $Build..."
    Invoke-WebRequest "$BaseUrl/$Tag/$Build.zip" -OutFile $archive `
        -Headers @{ 'User-Agent' = 'okplayer-fetch-natives' } -MaximumRetryCount 3 -RetryIntervalSec 5
    Assert-Sha256 -Path $archive -Expected $ZipSha256 -Name "$Build.zip"

    $zip = [System.IO.Compression.ZipFile]::OpenRead($archive)
    try {
        # Not ffprobe or ffplay: the player asks libmpv about media.
        $entry = $zip.GetEntry("$Build/bin/ffmpeg.exe")
        if (-not $entry) { throw "$Build.zip does not contain bin/ffmpeg.exe" }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $partial, $true)
    }
    finally { $zip.Dispose() }
    Assert-Sha256 -Path $partial -Expected $Sha256 -Name "ffmpeg.exe of $Build"
    Move-Item -LiteralPath $partial -Destination $exe -Force
}
finally {
    Remove-Item -LiteralPath $archive, $partial -Force -ErrorAction SilentlyContinue
}
Write-Host "Done: $exe (SHA-256 verified)"

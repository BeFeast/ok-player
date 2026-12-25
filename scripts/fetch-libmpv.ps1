#requires -Version 7
<#
.SYNOPSIS
  Fetch the pinned libmpv-2.dll into native\libmpv\ and verify its SHA-256.
.DESCRIPTION
  The playback engine. OkPlayer.App.csproj copies the file next to OkPlayer.exe.

  This is the only place the build is pinned: the GPL x86_64 build for every CPU
  (not -v3, not lgpl) from zhongfly/mpv-winbuild. To update it, change $Tag,
  $Build, $ArchiveSha256 and $Sha256 together, and the mpv commit in
  THIRD-PARTY-NOTICES.md, "Obtaining the source". The digest of the archive is on
  its release page; that of libmpv-2.dll has to be computed.

  Upstream keeps the builds of the last 30 days and deletes the others, so a pin
  has to be renewed, or served from somewhere else, within a month.

  A file that already has the pinned digest is kept without network access. Any
  other file is deleted first, so native\libmpv\ never holds an unverified or
  outdated engine, and a failed download or a wrong digest is an error. The
  archive is checked before it is opened. Both installer scripts call this one
  before they publish.

  -Verify checks a file that is somewhere else already, in a publish folder or an
  installed player, against the same digest. It downloads and changes nothing.
#>
param(
    [string]$Dest = (Join-Path $PSScriptRoot '..' 'native' 'libmpv'),
    [string]$Tag = '2026-12-24-af4a2cd749',
    [string]$Build = 'mpv-dev-x86_64-20261224-git-af4a2cd749',
    [string]$ArchiveSha256 = 'ead8b771123d1b2178dd9ecf5d6967b568e021f3be1a6fee94f2d7110e85fa43',
    [string]$Sha256 = '9d4227897d1f67afb141d910fc12a5924bf2a061e78886785ec69a799c124bf3',
    # Overridden only by scripts/tests/fetch-libmpv.Tests.ps1.
    [string]$BaseUrl = 'https://github.com/zhongfly/mpv-winbuild/releases/download',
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
    Write-Host "Verified: $Verify is libmpv-2.dll of $Build"
    return
}

$dll = Join-Path $Dest 'libmpv-2.dll'
if (Test-Path -LiteralPath $dll) {
    if ((Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash -eq $Sha256) {
        Write-Host "$Build already present: $dll"
        return
    }
    Write-Host "Replacing $dll, which is not from $Build"
    Remove-Item -LiteralPath $dll -Force
}

$sevenZip = (Get-Command 7z, 7za -ErrorAction SilentlyContinue | Select-Object -First 1)?.Source
if (-not $sevenZip) { $sevenZip = 'C:\Program Files\7-Zip\7z.exe' }

New-Item -ItemType Directory -Force $Dest | Out-Null
$folder = Convert-Path -LiteralPath $Dest
$archive = Join-Path $folder "$Build.7z.partial"
$unpacked = Join-Path $folder 'unpacked.partial'
try {
    Write-Host "Downloading $Build..."
    Invoke-WebRequest "$BaseUrl/$Tag/$Build.7z" -OutFile $archive `
        -Headers @{ 'User-Agent' = 'okplayer-fetch-natives' } -MaximumRetryCount 3 -RetryIntervalSec 5
    Assert-Sha256 -Path $archive -Expected $ArchiveSha256 -Name "$Build.7z"

    & $sevenZip e $archive "-o$unpacked" 'libmpv-2.dll' -y | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "7-Zip could not unpack $Build.7z ($LASTEXITCODE)" }
    $file = Join-Path $unpacked 'libmpv-2.dll'
    if (-not (Test-Path -LiteralPath $file)) { throw "$Build.7z does not contain libmpv-2.dll" }
    Assert-Sha256 -Path $file -Expected $Sha256 -Name "libmpv-2.dll of $Build"
    Move-Item -LiteralPath $file -Destination $dll -Force
}
finally {
    Remove-Item -LiteralPath $archive, $unpacked -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "Done: $dll (SHA-256 verified)"

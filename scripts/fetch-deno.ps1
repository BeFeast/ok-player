#requires -Version 7
<#
.SYNOPSIS
  Fetch the pinned deno.exe into native\deno\ and verify its SHA-256.
.DESCRIPTION
  yt-dlp needs a JavaScript runtime to read many YouTube videos; without one
  YouTube can answer with a bot check. OkPlayer.App.csproj copies the file next
  to OkPlayer.exe, beside yt-dlp.exe, as the bundled fallback used until the
  player has a newer release of its own in %LOCALAPPDATA%\OkPlayer\tools\deno.

  This is the only place the version is pinned. To update it, change $Version,
  $ZipSha256 and $Sha256 together; the digests are in the release's
  deno-x86_64-pc-windows-msvc.zip.sha256sum and
  deno-x86_64-pc-windows-msvc.sha256sum (the deno.exe inside the zip).

  A file that already has the pinned digest is kept without network access. Any
  other file is deleted first, so native\deno\ never holds an unverified or
  outdated executable, and a failed download or a wrong digest is an error.
  The archive is checked before it is opened. Both installer scripts call this
  one before they publish.
#>
param(
    [string]$Dest = (Join-Path $PSScriptRoot '..' 'native' 'deno'),
    [string]$Version = 'v2.9.10',
    [string]$ZipSha256 = 'a450f28de01bcad49005eb4a1963883e871c19a0a1f642292882e5d079f3482d',
    [string]$Sha256 = '428008ea031e5de664a50d321e1f628bde45d6d40d333e861868b1af412340b2',
    # Overridden only by scripts/tests/fetch-deno.Tests.ps1.
    [string]$BaseUrl = 'https://github.com/denoland/deno/releases/download'
)
$ErrorActionPreference = 'Stop'

function Assert-Sha256 {
    param([string]$Path, [string]$Expected, [string]$Name)
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Expected) { throw "$Name $Version has SHA-256 $actual, expected $Expected" }
}

$asset = 'deno-x86_64-pc-windows-msvc.zip'
$exe = Join-Path $Dest 'deno.exe'
if (Test-Path -LiteralPath $exe) {
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -eq $Sha256) {
        Write-Host "Deno $Version already present: $exe"
        return
    }
    Write-Host "Replacing $exe, which is not Deno $Version"
    Remove-Item -LiteralPath $exe -Force
}

New-Item -ItemType Directory -Force $Dest | Out-Null
# The .NET zip calls below do not know PowerShell's current folder.
$folder = Convert-Path -LiteralPath $Dest
$archive = Join-Path $folder "$asset.partial"
$partial = Join-Path $folder 'deno.exe.partial'
try {
    Write-Host "Downloading Deno $Version..."
    Invoke-WebRequest "$BaseUrl/$Version/$asset" -OutFile $archive `
        -Headers @{ 'User-Agent' = 'okplayer-fetch-natives' } -MaximumRetryCount 3 -RetryIntervalSec 5
    Assert-Sha256 -Path $archive -Expected $ZipSha256 -Name $asset

    $zip = [System.IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $entry = $zip.GetEntry('deno.exe')
        if (-not $entry) { throw "$asset $Version does not contain deno.exe" }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $partial, $true)
    }
    finally { $zip.Dispose() }
    Assert-Sha256 -Path $partial -Expected $Sha256 -Name 'deno.exe'
    Move-Item -LiteralPath $partial -Destination $exe -Force
}
finally {
    Remove-Item -LiteralPath $archive, $partial -Force -ErrorAction SilentlyContinue
}
Write-Host "Done: $exe (SHA-256 verified)"

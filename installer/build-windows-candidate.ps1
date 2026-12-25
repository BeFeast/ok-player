#requires -Version 7
<#
.SYNOPSIS
  Build one local Velopack package set for the rolling Windows candidate lane.
.DESCRIPTION
  This entry point never uploads or creates a release. It publishes the WinUI
  app from the caller's clean checkout, stamps the candidate update lane, and
  packs the distinct win-candidate channel for later identity verification and
  feed-last promotion by release-windows-candidate.yml.
#>
param(
  [Parameter(Mandatory = $true)]
  [string]$Version,
  [string]$OutputDirectory = 'artifacts\windows-candidate'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$publishDir = Join-Path $repo 'artifacts\windows-candidate-publish'
$releases = [System.IO.Path]::GetFullPath((Join-Path $repo $OutputDirectory))
$appProj = Join-Path $repo 'src\OkPlayer.App\OkPlayer.App.csproj'
$icon = Join-Path $repo 'src\OkPlayer.App\Assets\OkPlayer.ico'

$vpk = (Get-Command vpk -ErrorAction SilentlyContinue)?.Source
if (-not $vpk) { $vpk = Join-Path $env:USERPROFILE '.dotnet\tools\vpk.exe' }
if (-not (Test-Path $vpk)) { throw 'vpk 1.2.0 is required.' }

if (Test-Path $publishDir) { Remove-Item $publishDir -Recurse -Force }
if (Test-Path $releases) { Remove-Item $releases -Recurse -Force }
New-Item -ItemType Directory -Force -Path $publishDir, $releases | Out-Null

# The shared Rust core. The publish below copies the staged library next to the exe.
& (Join-Path $PSScriptRoot '..\scripts\build-windows-ffi.ps1')

# The pinned libmpv-2.dll, ffmpeg.exe, yt-dlp.exe and deno.exe, so a package never carries another version left in native\.
& (Join-Path $PSScriptRoot '..\scripts\fetch-libmpv.ps1')
& (Join-Path $PSScriptRoot '..\scripts\fetch-ffmpeg.ps1')
& (Join-Path $PSScriptRoot '..\scripts\fetch-yt-dlp.ps1')
& (Join-Path $PSScriptRoot '..\scripts\fetch-deno.ps1')

$publishArgs = @(
  'publish', $appProj,
  '-c', 'Release',
  '-r', 'win-x64',
  '-o', $publishDir,
  "-p:Version=$Version",
  '-p:OkPlayerWindowsCandidate=true'
)
dotnet @publishArgs
if ($LASTEXITCODE -ne 0) { throw "dotnet publish failed ($LASTEXITCODE)" }
foreach ($name in @('okp_ffi.dll', 'libmpv-2.dll', 'ffmpeg.exe', 'yt-dlp.exe', 'deno.exe')) {
  if (-not (Test-Path (Join-Path $publishDir $name))) { throw "The publish output has no $name." }
}
& (Join-Path $PSScriptRoot '..\scripts\fetch-libmpv.ps1') -Verify (Join-Path $publishDir 'libmpv-2.dll')
& (Join-Path $PSScriptRoot '..\scripts\fetch-ffmpeg.ps1') -Verify (Join-Path $publishDir 'ffmpeg.exe')

Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $publishDir 'LICENSE.txt') -Force
Copy-Item (Join-Path $repo 'THIRD-PARTY-NOTICES.md') $publishDir -Force
Copy-Item (Join-Path $repo 'README.md') $publishDir -Force

$packArgs = @(
  'pack',
  '--packId', 'com.befeast.okplayer',
  '--packTitle', 'OK Player Candidate',
  '--packAuthors', 'BeFeast',
  '--packVersion', $Version,
  '--packDir', $publishDir,
  '--mainExe', 'OkPlayer.exe',
  '--icon', $icon,
  '--channel', 'win-candidate',
  '--outputDir', $releases
)
& $vpk @packArgs
if ($LASTEXITCODE -ne 0) { throw "vpk pack failed ($LASTEXITCODE)" }

$feed = Join-Path $releases 'releases.win-candidate.json'
if (-not (Test-Path $feed)) { throw 'Velopack did not produce releases.win-candidate.json.' }

# This lane never installs what it packs, so look inside the package itself.
$full = @(Get-ChildItem $releases -Filter '*-full.nupkg')
if ($full.Count -ne 1) { throw "Expected one full package, found $($full.Count)." }
$zip = [System.IO.Compression.ZipFile]::OpenRead($full[0].FullName)
try {
  foreach ($name in @('okp_ffi.dll', 'libmpv-2.dll', 'ffmpeg.exe', 'yt-dlp.exe', 'deno.exe')) {
    $bundled = @($zip.Entries | Where-Object { $_.Name -eq $name -and $_.Length -gt 0 })
    if ($bundled.Count -ne 1) { throw "$($full[0].Name) does not contain $name." }
  }
}
finally { $zip.Dispose() }
Write-Host "Windows candidate package set written to $releases"

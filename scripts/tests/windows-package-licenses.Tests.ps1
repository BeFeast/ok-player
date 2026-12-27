#requires -Version 7
<#
The licence documents, asked of the Windows package rather than of its recipe (issue #757).

installer/build-velopack.ps1 runs for real in a fixture root. The Rust core, the fetched natives,
`dotnet publish` and vpk are stand-ins; the stand-in vpk zips the directory it is told to pack,
as a .nupkg is a zip. The documents are then compared byte for byte inside that zip. So this
proves what the script hands to vpk. What Velopack and the installer do with it is checked on an
installed tree by assert-windows-installed-tree.ps1, in the Windows package lane on main.

The script then runs again with a damaged recipe, which has to be noticed. Runs anywhere pwsh 7
runs: no Windows, no .NET SDK, no network.
#>
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("okp-package-licenses-" + [guid]::NewGuid())
$documents = [ordered]@{
  'LICENSE.txt'            = 'LICENSE'
  'LICENSE.LGPL-3.0.txt'   = 'LICENSE.LGPL-3.0'
  'THIRD-PARTY-NOTICES.md' = 'THIRD-PARTY-NOTICES.md'
}
$failures = 0

function New-Fixture {
  param([string]$Name, [scriptblock]$Damage)
  $root = Join-Path $work $Name
  foreach ($directory in 'installer', 'scripts', 'src/OkPlayer.App') {
    New-Item -ItemType Directory -Force -Path (Join-Path $root $directory) | Out-Null
  }
  foreach ($document in $documents.Values) { Copy-Item (Join-Path $repo $document) $root }
  Set-Content (Join-Path $root 'src/OkPlayer.App/OkPlayer.App.csproj') '<Version>1.2.3</Version>'
  foreach ($script in 'build-windows-ffi', 'fetch-libmpv', 'fetch-ffmpeg', 'fetch-yt-dlp', 'fetch-deno') {
    Set-Content (Join-Path $root "scripts/$script.ps1") 'param([string]$Verify)'
  }
  $recipe = Get-Content -Raw (Join-Path $repo 'installer/build-velopack.ps1')
  if ($Damage) {
    $damaged = & $Damage $recipe
    # A control that changed nothing would prove nothing.
    if ($damaged -eq $recipe) { throw "The control '$Name' matched nothing in build-velopack.ps1" }
    $recipe = $damaged
  }
  [System.IO.File]::WriteAllText((Join-Path $root 'installer/build-velopack.ps1'), $recipe)
  return $root
}

# Package the fixture and return what is wrong with the documents in the package.
function Get-PackageProblem {
  param([string]$Root)
  & (Join-Path $Root 'installer/build-velopack.ps1') *> (Join-Path $Root 'log')
  $zip = [System.IO.Compression.ZipFile]::OpenRead((Join-Path $Root 'artifacts/releases/OkPlayer-1.2.3-full.nupkg'))
  try {
    foreach ($name in $documents.Keys) {
      $entry = $zip.GetEntry("lib/app/$name")
      if (-not $entry) { "no $name"; continue }
      $stream = $entry.Open()
      try { $packed = (Get-FileHash -InputStream $stream).Hash } finally { $stream.Dispose() }
      if ($packed -ne (Get-FileHash (Join-Path $repo $documents[$name])).Hash) { "wrong text in $name" }
    }
  }
  finally { $zip.Dispose() }
}

function Assert-Package {
  param([string]$Label, [string]$Root, [string]$Expected = '')
  $problem = @(Get-PackageProblem $Root) -join ', '
  if ($problem -eq $Expected) { Write-Host "ok: $Label"; return }
  Write-Host "FAIL: $Label - expected '$Expected', found '$problem'"
  $script:failures++
}

$path = $env:PATH
try {
  $bin = Join-Path $work 'bin'
  New-Item -ItemType Directory -Force -Path $bin | Out-Null
  Set-Content (Join-Path $bin 'dotnet.ps1') @'
$out = $args[[array]::IndexOf($args, '-o') + 1]
New-Item -ItemType Directory -Force -Path $out | Out-Null
foreach ($name in 'OkPlayer.exe', 'okp_ffi.dll', 'libmpv-2.dll', 'ffmpeg.exe', 'yt-dlp.exe', 'deno.exe') {
  Set-Content (Join-Path $out $name) 'stub'
}
exit 0
'@
  Set-Content (Join-Path $bin 'vpk.ps1') @'
$packDir = $args[[array]::IndexOf($args, '--packDir') + 1]
$output = $args[[array]::IndexOf($args, '--outputDir') + 1]
$version = $args[[array]::IndexOf($args, '--packVersion') + 1]
$tree = Join-Path $output 'tree'
New-Item -ItemType Directory -Path (Join-Path $tree 'lib') | Out-Null
Copy-Item -Recurse $packDir (Join-Path $tree 'lib/app')
[System.IO.Compression.ZipFile]::CreateFromDirectory($tree, (Join-Path $output "OkPlayer-$version-full.nupkg"))
exit 0
'@
  $env:PATH = $bin + [System.IO.Path]::PathSeparator + $path

  Assert-Package 'the package carries every licence document' (New-Fixture 'intact')

  Assert-Package 'control: a document that is no longer copied is noticed' `
    (New-Fixture 'dropped' { $args[0] -replace "(?m)^Copy-Item .*'LICENSE\.LGPL-3\.0'.*$", '' }) `
    'no LICENSE.LGPL-3.0.txt'

  # The two below leave every name in the recipe, so reading it finds nothing.
  Assert-Package 'control: a document lost before packing is noticed' `
    (New-Fixture 'lost' {
        $args[0] -replace '(?m)^& \$vpk pack ', "Remove-Item (Join-Path `$publishDir 'LICENSE.txt')`n`$0"
      }) 'no LICENSE.txt'
  Assert-Package 'control: another text under the name is noticed' `
    (New-Fixture 'wrong-text' {
        $args[0] -replace '(?m)^& \$vpk pack ', "Copy-Item (Join-Path `$publishDir 'LICENSE.txt') (Join-Path `$publishDir 'LICENSE.LGPL-3.0.txt') -Force`n`$0"
      }) 'wrong text in LICENSE.LGPL-3.0.txt'
}
finally {
  $env:PATH = $path
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures -gt 0) { throw "$failures Windows package licence test(s) failed." }
Write-Host 'Windows package licence tests passed.'

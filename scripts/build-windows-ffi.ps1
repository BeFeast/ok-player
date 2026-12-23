#requires -Version 7
<#
.SYNOPSIS
  Build the shared Rust core as okp_ffi.dll and stage it for the Windows app.
.DESCRIPTION
  Builds the okp-ffi crate in release for x86_64-pc-windows-msvc and copies the
  library to native\okp-ffi\okp_ffi.dll, where OkPlayer.App.csproj picks it up
  for the build output and the publish directory. The staged library is then
  loaded and asked for its ABI version, so a file that cannot load on Windows
  fails here and not in the installed app.

  The build is incremental. Both installer scripts call this one, so a package
  always carries the core of the checkout it was packed from.
#>
$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'okp_ffi.dll is built on Windows with the MSVC toolchain.' }

$repo = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
$manifest = Join-Path $repo 'rust\Cargo.toml'
$stageDir = Join-Path $repo 'native\okp-ffi'
$staged = Join-Path $stageDir 'okp_ffi.dll'
$targetDir = if ($env:CARGO_TARGET_DIR) { [System.IO.Path]::GetFullPath($env:CARGO_TARGET_DIR, $PWD.Path) }
             else { Join-Path $repo 'rust\target' }

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
  throw "cargo not found. Install Rust with the $target target (scripts\bootstrap-windows-dev-vm.ps1)."
}

# The app ships self-contained, so the library must not need the Visual C++
# redistributable: link the C runtime statically. RUSTFLAGS replaces the flags
# from cargo's own configuration, so extend it when the caller already set it.
$priorFlags = $env:RUSTFLAGS
$env:RUSTFLAGS = "$priorFlags -C target-feature=+crt-static".Trim()
try {
  cargo build --locked --release --manifest-path $manifest -p okp-ffi --target $target --target-dir $targetDir
  if ($LASTEXITCODE -ne 0) { throw "cargo build -p okp-ffi failed ($LASTEXITCODE)" }
} finally {
  $env:RUSTFLAGS = $priorFlags
}

New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
Copy-Item (Join-Path $targetDir "$target\release\okp_ffi.dll") $staged -Force

Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
public delegate uint OkpCoreAbiVersion();
'@
$library = [System.Runtime.InteropServices.NativeLibrary]::Load($staged)
try {
  $export = [System.Runtime.InteropServices.NativeLibrary]::GetExport($library, 'okp_core_abi_version')
  $abi = [System.Runtime.InteropServices.Marshal]::GetDelegateForFunctionPointer($export, [OkpCoreAbiVersion]).Invoke()
} finally {
  # Release the file so the next build in this session can replace it.
  [System.Runtime.InteropServices.NativeLibrary]::Free($library)
}
if ($abi -lt 1) { throw "okp_ffi.dll reported ABI version $abi" }
Write-Host "Staged $staged ($((Get-Item $staged).Length) bytes, ABI version $abi)"

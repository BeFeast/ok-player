#requires -Version 7
# Behaviour tests for scripts/fetch-libmpv.ps1 against a loopback server, so they
# run anywhere pwsh runs and never touch the real release.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$fetch = Join-Path (Split-Path -Parent $PSScriptRoot) 'fetch-libmpv.ps1'
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("okp-fetch-libmpv-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work -Force | Out-Null

function Get-Sha256 {
    param([byte[]]$Bytes)
    [System.Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
}

function New-Archive {
    param([string]$EntryName, [byte[]]$Bytes)
    $folder = Join-Path $work ([guid]::NewGuid())
    New-Item -ItemType Directory -Path $folder | Out-Null
    [System.IO.File]::WriteAllBytes((Join-Path $folder $EntryName), $Bytes)
    & $sevenZip a (Join-Path $folder 'archive.7z') (Join-Path $folder $EntryName) | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "7-Zip ended with $LASTEXITCODE" }
    return , [System.IO.File]::ReadAllBytes((Join-Path $folder 'archive.7z'))
}

$sevenZip = (Get-Command 7z, 7za -ErrorAction SilentlyContinue | Select-Object -First 1)?.Source
if (-not $sevenZip) { $sevenZip = 'C:\Program Files\7-Zip\7z.exe' }
$released = [System.Text.Encoding]::ASCII.GetBytes('the released bytes')
$dllSha = Get-Sha256 $released
$goodArchive = New-Archive -EntryName 'libmpv-2.dll' -Bytes $released
$goodArchiveSha = Get-Sha256 $goodArchive
$otherArchive = New-Archive -EntryName 'other.dll' -Bytes $released
$otherArchiveSha = Get-Sha256 $otherArchive
$wrongSha = '0' * 64

# Tag build-1 is the release, build-2 has an archive without libmpv-2.dll.
$routes = @{ '/build-1/build-1.7z' = $goodArchive; '/build-2/build-1.7z' = $otherArchive }

# Pick a free port, then serve $routes only.
$probe = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$probe.Start()
$port = $probe.LocalEndpoint.Port
$probe.Stop()
$listener = [System.Net.HttpListener]::new()
$listener.Prefixes.Add("http://localhost:$port/")
$listener.Start()
$server = Start-ThreadJob -ScriptBlock {
    $listener = $using:listener
    $routes = $using:routes
    while ($listener.IsListening) {
        try { $context = $listener.GetContext() } catch { break }
        $body = $routes[$context.Request.Url.AbsolutePath]
        if ($body) { $context.Response.OutputStream.Write($body) }
        else { $context.Response.StatusCode = 404 }
        $context.Response.Close()
    }
}

$live = "http://localhost:$port"
$offline = 'http://localhost:1'
$failures = 0

function Test-Fetch {
    param(
        [string]$Label,
        [string]$Existing,          # content already at the destination
        [string]$Tag = 'build-1',
        [string]$ArchiveSha256 = $goodArchiveSha,
        [string]$Sha256 = $dllSha,
        [string]$BaseUrl = $live,
        [string]$Fails,             # expected error text; empty means success
        [string]$Content            # expected final content; empty means no file
    )
    $dest = Join-Path $work ([guid]::NewGuid())
    $dll = Join-Path $dest 'libmpv-2.dll'
    if ($Existing) {
        New-Item -ItemType Directory -Path $dest | Out-Null
        [System.IO.File]::WriteAllText($dll, $Existing)
    }
    $message = ''
    try { & $fetch -Dest $dest -Tag $Tag -Build 'build-1' -ArchiveSha256 $ArchiveSha256 -Sha256 $Sha256 -BaseUrl $BaseUrl 6>$null }
    catch { $message = $_.Exception.Message }

    $problem = $null
    $final = if (Test-Path -LiteralPath $dll) { [System.IO.File]::ReadAllText($dll) } else { '' }
    if ($Fails -and $message -notlike "*$Fails*") { $problem = "expected the error '$Fails', got '$message'" }
    elseif (-not $Fails -and $message) { $problem = "failed: $message" }
    elseif ($final -cne $Content) { $problem = "the destination holds '$final', expected '$Content'" }
    elseif (Get-ChildItem -LiteralPath $dest -Filter '*.partial') { $problem = 'a partial download was left behind' }

    if ($problem) {
        Write-Host "FAIL: $Label - $problem"
        $script:failures++
    }
    else { Write-Host "ok: $Label" }
}

try {
    Test-Fetch -Label 'a download with the pinned digests is unpacked and installed' `
        -Content 'the released bytes'
    Test-Fetch -Label 'an archive with another digest is refused and not kept' `
        -ArchiveSha256 $wrongSha -Fails "build-1.7z has SHA-256 $goodArchiveSha, expected $wrongSha"
    Test-Fetch -Label 'an engine with another digest is refused and not kept' `
        -Sha256 $wrongSha -Fails "libmpv-2.dll of build-1 has SHA-256 $dllSha, expected $wrongSha"
    Test-Fetch -Label 'an archive without libmpv-2.dll is refused' `
        -Tag 'build-2' -ArchiveSha256 $otherArchiveSha -Fails 'does not contain libmpv-2.dll'
    Test-Fetch -Label 'a file with the pinned digest is kept without network' `
        -Existing 'the released bytes' -BaseUrl $offline -Content 'the released bytes'
    Test-Fetch -Label 'an outdated file is replaced' `
        -Existing 'an older release' -Content 'the released bytes'
    Test-Fetch -Label 'an outdated file does not survive a failed download' `
        -Existing 'an older release' -Tag 'latest' -Fails '404'

    # -Verify looks at a file elsewhere: a space in the path, no network, and nothing is changed.
    $elsewhere = Join-Path $work 'a published player'
    New-Item -ItemType Directory -Path $elsewhere | Out-Null
    $untouched = Join-Path $work 'untouched'
    foreach ($case in @(
            @{ Label = 'a published file with the pinned digest passes'; Name = 'good.dll'; Content = 'the released bytes'; Fails = '' },
            @{ Label = 'another engine in a package is refused'; Name = 'other.dll'; Content = 'a working engine of another build'; Fails = "expected $dllSha" },
            @{ Label = 'a package without the file is refused'; Name = 'missing.dll'; Content = ''; Fails = 'There is no file to verify' })) {
        $file = Join-Path $elsewhere $case.Name
        if ($case.Content) { [System.IO.File]::WriteAllText($file, $case.Content) }
        $message = ''
        try { & $fetch -Verify $file -Dest $untouched -Sha256 $dllSha -BaseUrl $offline 6>$null } catch { $message = $_.Exception.Message }
        $kept = if (Test-Path -LiteralPath $file) { [System.IO.File]::ReadAllText($file) } else { '' }
        $asExpected = if ($case.Fails) { $message -like "*$($case.Fails)*" } else { -not $message }
        if ($asExpected -and $kept -ceq $case.Content -and -not (Test-Path -LiteralPath $untouched)) { Write-Host "ok: $($case.Label)" }
        else {
            Write-Host "FAIL: $($case.Label) - message '$message', the file holds '$kept'"
            $failures++
        }
    }
}
finally {
    $listener.Stop()
    $server | Remove-Job -Force
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures -gt 0) { throw "$failures libmpv fetch test(s) failed." }
Write-Host 'libmpv fetch tests passed.'

#requires -Version 7
# Behaviour tests for scripts/fetch-ffmpeg.ps1 against a loopback server, so they
# run anywhere pwsh runs and never touch the real release.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$fetch = Join-Path (Split-Path -Parent $PSScriptRoot) 'fetch-ffmpeg.ps1'
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("okp-fetch-ffmpeg-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work -Force | Out-Null

function Get-Sha256 {
    param([byte[]]$Bytes)
    [System.Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
}

function New-Zip {
    param([string]$EntryName, [byte[]]$Bytes)
    $buffer = [System.IO.MemoryStream]::new()
    $zip = [System.IO.Compression.ZipArchive]::new($buffer, [System.IO.Compression.ZipArchiveMode]::Create, $true)
    $stream = $zip.CreateEntry($EntryName).Open()
    $stream.Write($Bytes)
    $stream.Dispose()
    $zip.Dispose()
    return , $buffer.ToArray()
}

$released = [System.Text.Encoding]::ASCII.GetBytes('the released bytes')
$exeSha = Get-Sha256 $released
$goodZip = New-Zip -EntryName 'build-1/bin/ffmpeg.exe' -Bytes $released
$goodZipSha = Get-Sha256 $goodZip
$otherZip = New-Zip -EntryName 'build-1/bin/ffprobe.exe' -Bytes $released
$otherZipSha = Get-Sha256 $otherZip
$wrongSha = '0' * 64

# Tag autobuild-1 is the release, autobuild-2 has an archive without ffmpeg.exe.
$routes = @{ '/autobuild-1/build-1.zip' = $goodZip; '/autobuild-2/build-1.zip' = $otherZip }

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
        [string]$Tag = 'autobuild-1',
        [string]$ZipSha256 = $goodZipSha,
        [string]$Sha256 = $exeSha,
        [string]$BaseUrl = $live,
        [string]$Fails,             # expected error text; empty means success
        [string]$Content            # expected final content; empty means no file
    )
    $dest = Join-Path $work ([guid]::NewGuid())
    $exe = Join-Path $dest 'ffmpeg.exe'
    if ($Existing) {
        New-Item -ItemType Directory -Path $dest | Out-Null
        [System.IO.File]::WriteAllText($exe, $Existing)
    }
    $message = ''
    try { & $fetch -Dest $dest -Tag $Tag -Build 'build-1' -ZipSha256 $ZipSha256 -Sha256 $Sha256 -BaseUrl $BaseUrl 6>$null }
    catch { $message = $_.Exception.Message }

    $problem = $null
    $final = if (Test-Path -LiteralPath $exe) { [System.IO.File]::ReadAllText($exe) } else { '' }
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
        -ZipSha256 $wrongSha -Fails "build-1.zip has SHA-256 $goodZipSha, expected $wrongSha"
    Test-Fetch -Label 'an executable with another digest is refused and not kept' `
        -Sha256 $wrongSha -Fails "ffmpeg.exe of build-1 has SHA-256 $exeSha, expected $wrongSha"
    Test-Fetch -Label 'an archive without ffmpeg.exe is refused' `
        -Tag 'autobuild-2' -ZipSha256 $otherZipSha -Fails 'does not contain bin/ffmpeg.exe'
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
            @{ Label = 'a published file with the pinned digest passes'; Name = 'good.exe'; Content = 'the released bytes'; Fails = '' },
            @{ Label = 'another ffmpeg in a package is refused'; Name = 'other.exe'; Content = 'a working ffmpeg of another build'; Fails = "expected $exeSha" },
            @{ Label = 'a package without the file is refused'; Name = 'missing.exe'; Content = ''; Fails = 'There is no file to verify' })) {
        $file = Join-Path $elsewhere $case.Name
        if ($case.Content) { [System.IO.File]::WriteAllText($file, $case.Content) }
        $message = ''
        try { & $fetch -Verify $file -Dest $untouched -Sha256 $exeSha -BaseUrl $offline 6>$null } catch { $message = $_.Exception.Message }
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

if ($failures -gt 0) { throw "$failures ffmpeg fetch test(s) failed." }
Write-Host 'ffmpeg fetch tests passed.'

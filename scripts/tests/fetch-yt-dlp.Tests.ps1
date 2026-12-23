#requires -Version 7
# Behaviour tests for scripts/fetch-yt-dlp.ps1 against a loopback server, so they
# run anywhere pwsh runs and never touch the real release.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$fetch = Join-Path (Split-Path -Parent $PSScriptRoot) 'fetch-yt-dlp.ps1'
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("okp-fetch-yt-dlp-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work -Force | Out-Null

$served = [System.Text.Encoding]::ASCII.GetBytes('the released bytes')
$servedSha = [System.Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData($served)).ToLowerInvariant()
$wrongSha = '0' * 64

# Pick a free port, then serve $served for /1.2.3/yt-dlp.exe only.
$probe = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$probe.Start()
$port = $probe.LocalEndpoint.Port
$probe.Stop()
$listener = [System.Net.HttpListener]::new()
$listener.Prefixes.Add("http://localhost:$port/")
$listener.Start()
$server = Start-ThreadJob -ScriptBlock {
    $listener = $using:listener
    while ($listener.IsListening) {
        try { $context = $listener.GetContext() } catch { break }
        if ($context.Request.Url.AbsolutePath -eq '/1.2.3/yt-dlp.exe') {
            $context.Response.OutputStream.Write($using:served)
        }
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
        [string]$Version = '1.2.3',
        [string]$Sha256,
        [string]$BaseUrl,
        [string]$Fails,             # expected error text; empty means success
        [string]$Content            # expected final content; empty means no file
    )
    $dest = Join-Path $work ([guid]::NewGuid())
    $exe = Join-Path $dest 'yt-dlp.exe'
    if ($Existing) {
        New-Item -ItemType Directory -Path $dest | Out-Null
        [System.IO.File]::WriteAllText($exe, $Existing)
    }
    $message = ''
    try { & $fetch -Dest $dest -Version $Version -Sha256 $Sha256 -BaseUrl $BaseUrl 6>$null }
    catch { $message = $_.Exception.Message }

    $problem = $null
    $final = if (Test-Path -LiteralPath $exe) { [System.IO.File]::ReadAllText($exe) } else { '' }
    if ($Fails -and $message -notlike "*$Fails*") { $problem = "expected the error '$Fails', got '$message'" }
    elseif (-not $Fails -and $message) { $problem = "failed: $message" }
    elseif ($final -cne $Content) { $problem = "the destination holds '$final', expected '$Content'" }
    elseif (Test-Path -LiteralPath "$exe.partial") { $problem = 'a partial download was left behind' }

    if ($problem) {
        Write-Host "FAIL: $Label - $problem"
        $script:failures++
    }
    else { Write-Host "ok: $Label" }
}

try {
    Test-Fetch -Label 'a download with the pinned digest is installed' `
        -Sha256 $servedSha -BaseUrl $live -Content 'the released bytes'
    Test-Fetch -Label 'a download with another digest is refused and not kept' `
        -Sha256 $wrongSha -BaseUrl $live -Fails "expected $wrongSha"
    Test-Fetch -Label 'a file with the pinned digest is kept without network' `
        -Existing 'the released bytes' -Sha256 $servedSha -BaseUrl $offline -Content 'the released bytes'
    Test-Fetch -Label 'an outdated file is replaced' `
        -Existing 'an older release' -Sha256 $servedSha -BaseUrl $live -Content 'the released bytes'
    Test-Fetch -Label 'an outdated file does not survive a failed download' `
        -Existing 'an older release' -Version '9.9.9' -Sha256 $servedSha -BaseUrl $live -Fails '404'
}
finally {
    $listener.Stop()
    $server | Remove-Job -Force
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures -gt 0) { throw "$failures yt-dlp fetch test(s) failed." }
Write-Host 'yt-dlp fetch tests passed.'

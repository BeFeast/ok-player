#requires -Version 7
# Behaviour tests for scripts/gated-windows-release.ps1. GitHub is a function named gh here, so they run anywhere pwsh
# runs, and nothing is asked of the real one.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$script = Join-Path (Split-Path -Parent $PSScriptRoot) 'gated-windows-release.ps1'
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("okp-gated-release-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
$failures = 0
$sha = 'a' * 40
$built = '1.2.0-beta.3'

function New-Packages([string]$Folder, [string]$Version = $built) {
    New-Item -ItemType Directory -Path $Folder | Out-Null
    $assets = foreach ($kind in 'full', 'delta') {
        $name = "OkPlayer-$Version-$kind.nupkg"
        Set-Content (Join-Path $Folder $name) "the $kind package"
        [ordered]@{ PackageId = 'OkPlayer'; Version = $Version; Type = $kind; FileName = $name; SHA256 = (Get-FileHash (Join-Path $Folder $name)).Hash }
    }
    # vpk leaves the package it made the delta from in the feed of the folder.
    $older = [ordered]@{ PackageId = 'OkPlayer'; Version = '1.1.0'; Type = 'Full'; FileName = 'OkPlayer-1.1.0-full.nupkg'; SHA256 = '0' * 64 }
    foreach ($name in 'OkPlayer-win-Setup.exe', 'OkPlayer-win-Portable.zip') { Set-Content (Join-Path $Folder $name) $name }
    @{ Assets = @($assets) + $older } | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $Folder 'releases.win.json')
    @("OkPlayer-$Version-full.nupkg", "OkPlayer-$Version-delta.nupkg", 'OkPlayer-win-Setup.exe', 'OkPlayer-win-Portable.zip') |
        ForEach-Object { @{ RelativeFileName = $_; Type = 0 } } | ConvertTo-Json | Set-Content (Join-Path $Folder 'assets.win.json')
}

function Add-Record([string]$Folder, [string]$Version = $built, [string]$Commit = $sha, [int]$Attempt = 2) {
    & $script -Record -Folder $Folder -Version $Version -Commit $Commit -Run 77 -Attempt $Attempt 6>$null
}

# What GitHub has. Every case starts from a run that can be published and spoils one thing.
function New-GitHub {
    $packages = Join-Path $work ([guid]::NewGuid())
    New-Packages $packages
    Add-Record $packages
    return @{
        Run = @{ path = '.github/workflows/release-windows.yml'; event = 'workflow_dispatch'; head_branch = 'main'; head_sha = $sha
            head_repository = @{ full_name = 'o/r' }; status = 'completed'; conclusion = 'success'; run_attempt = 2 }
        Compare = 'behind'
        Artifacts = @(@{ name = 'ok-player-windows-installer-77-2'; expired = $false }, @{ name = 'ok-player-windows-release-logs-77-2'; expired = $false })
        Tag = $null; TagObject = $null; Releases = @('v1.1.0', 'linux-v1.2.0-beta.3'); Packages = $packages; Broken = $false
    }
}

function gh {
    $global:LASTEXITCODE = 0
    $line = $args -join ' '
    $answer = switch -Regex ($line) {
        '^api repos/o/r/actions/runs/77$' { $hub.Run; break }
        '^api repos/o/r/compare/main\.\.\.a{40}$' { @{ status = $hub.Compare }; break }
        '^api repos/o/r/actions/runs/77/artifacts' { @{ artifacts = $hub.Artifacts }; break }
        '^api repos/o/r/git/ref/tags/v1\.2\.0-beta\.\d$' { if ($hub.Tag) { @{ object = $hub.Tag } }; break }
        '^api repos/o/r/git/tags/' { @{ object = $hub.TagObject }; break }
        '^api --paginate repos/o/r/releases' { return $hub.Releases }
        '^run download 77 --repo o/r --name ok-player-windows-installer-77-2 --dir ' {
            New-Item -ItemType Directory -Force -Path $args[-1] | Out-Null
            Copy-Item (Join-Path $hub.Packages '*') $args[-1]
            return
        }
        '^api repos/o/r/actions/runs/' { break }
        default { throw "Nobody expected: gh $line" }
    }
    if ($hub.Broken) { $global:LASTEXITCODE = 1; return 'gh: Server Error (HTTP 502)' }
    if ($null -eq $answer) { $global:LASTEXITCODE = 1; return 'gh: Not Found (HTTP 404)' }
    return ($answer | ConvertTo-Json -Depth 6)
}

function Test-FromRun([string]$Label, [scriptblock]$Spoil = {}, [string]$Fails, [string]$Version = $built, [string]$Run = '77') {
    $hub = New-GitHub
    & $Spoil
    $folder = Join-Path $work ([guid]::NewGuid())
    $env:GITHUB_OUTPUT = Join-Path $work ([guid]::NewGuid())
    $message = ''
    try { & $script -FromRun $Run -Folder $folder -Version $Version -Repository 'o/r' 6>$null } catch { $message = $_.Exception.Message }
    $said = if (Test-Path $env:GITHUB_OUTPUT) { (Get-Content $env:GITHUB_OUTPUT -Raw).Trim() } else { '' }
    $good = if ($Fails) { $message -like "*$Fails*" -and -not $said } else { -not $message -and $said -eq "commit=$sha" -and (Test-Path (Join-Path $folder 'OkPlayer-win-Setup.exe')) }
    if ($good) { Write-Host "ok: $Label" } else { Write-Host "FAIL: $Label - message '$message', output '$said'"; $script:failures++ }
}

$before = $env:GITHUB_OUTPUT
try {
    Test-FromRun 'a green run on main gives its packages and its commit, wherever main is now'
    Test-FromRun 'a tag that is on the commit already is fine' { $hub.Tag = @{ type = 'commit'; sha = $sha } }
    Test-FromRun 'an annotated tag that is on the commit is fine' { $hub.Tag = @{ type = 'tag'; sha = 'c' * 40 }; $hub.TagObject = @{ type = 'commit'; sha = $sha } }

    Test-FromRun 'the address in place of the number is refused' -Run 'https://github.com/o/r/actions/runs/77' -Fails 'is not the number of a run'
    Test-FromRun 'a run that is not there is refused' -Run '78' -Fails 'There is no run 78'
    Test-FromRun 'a run of another workflow is refused' { $hub.Run.path = '.github/workflows/windows-package.yml' } -Fails 'not of .github/workflows/release-windows.yml'
    Test-FromRun 'a run nobody started by hand is refused' { $hub.Run.event = 'push' } -Fails 'was started by push'
    Test-FromRun 'a run of another branch is refused' { $hub.Run.head_branch = 'fix/something' } -Fails 'not from main'
    Test-FromRun 'main of a fork is refused' { $hub.Run.head_repository.full_name = 'x/r' } -Fails 'not from main'
    Test-FromRun 'a red run is refused' { $hub.Run.conclusion = 'failure' } -Fails 'is not green: completed failure'
    Test-FromRun 'a run that has not ended is refused' { $hub.Run.status = 'in_progress'; $hub.Run.conclusion = $null } -Fails 'is not green: in_progress'
    Test-FromRun 'a commit that is no longer on main is refused' { $hub.Compare = 'diverged' } -Fails 'is not on main'
    Test-FromRun 'a run without packages is refused' { $hub.Artifacts = @($hub.Artifacts[1]) } -Fails 'left no packages'
    Test-FromRun 'the packages of an earlier attempt are not taken' { $hub.Artifacts[0].name = 'ok-player-windows-installer-77-1' } -Fails 'left no packages'
    Test-FromRun 'packages that have expired are refused' { $hub.Artifacts[0].expired = $true } -Fails 'have expired'
    Test-FromRun 'a tag on another commit is refused' { $hub.Tag = @{ type = 'commit'; sha = 'b' * 40 } } -Fails "The tag v$built is on bbbb"
    Test-FromRun 'an annotated tag on another commit is refused' { $hub.Tag = @{ type = 'tag'; sha = $sha }; $hub.TagObject = @{ type = 'commit'; sha = 'b' * 40 } } -Fails "The tag v$built is on bbbb"
    Test-FromRun 'a version that has a release or a draft is refused' { $hub.Releases += "v$built" } -Fails 'a release or a draft'
    Test-FromRun 'an answer that is an error is not taken for "there is none"' { $hub.Broken = $true } -Fails 'GitHub did not answer'

    Test-FromRun 'a run of before the record is refused' { Remove-Item (Join-Path $hub.Packages 'gated-release.json') } -Fails 'left no gated-release.json'
    Test-FromRun 'another version is refused' -Version '1.2.0-beta.4' -Fails 'is for version 1.2.0-beta.3, not 1.2.0-beta.4'
    Test-FromRun 'packages of another commit are refused' { Add-Record $hub.Packages -Commit ('b' * 40) } -Fails 'The packages say they are of run 77'
    Test-FromRun 'packages of another attempt are refused' { Add-Record $hub.Packages -Attempt 1 } -Fails 'attempt 1'
    foreach ($name in 'OkPlayer-win-Setup.exe', 'OkPlayer-win-Portable.zip', "OkPlayer-$built-full.nupkg", "OkPlayer-$built-delta.nupkg", 'releases.win.json', 'assets.win.json') {
        Test-FromRun "packages without $name are refused" { Remove-Item (Join-Path $hub.Packages $name) } -Fails "there is no $name"
    }
    Test-FromRun 'another Setup.exe than the recorded one is refused' { Set-Content (Join-Path $hub.Packages 'OkPlayer-win-Setup.exe') 'other' } -Fails 'is not the file that run 77 recorded'
    Test-FromRun 'a package that the feed does not know is refused' { Set-Content (Join-Path $hub.Packages "OkPlayer-$built-full.nupkg") 'other' } -Fails 'is not the file that releases.win.json lists'

    # -Record refuses the same sets, so that such a run is red at once.
    foreach ($case in @(
            @{ Label = 'a set without a delta is not recorded'; Spoil = { param($Folder) Remove-Item (Join-Path $Folder "OkPlayer-$built-delta.nupkg") }; Fails = 'there is no OkPlayer-1.2.0-beta.3-delta.nupkg' },
            @{ Label = 'an empty Setup.exe is not recorded'; Spoil = { param($Folder) Set-Content (Join-Path $Folder 'OkPlayer-win-Setup.exe') '' -NoNewline }; Fails = 'there is no OkPlayer-win-Setup.exe' },
            @{ Label = 'a set that Velopack would upload in part is not recorded'; Spoil = { param($Folder) Set-Content (Join-Path $Folder 'assets.win.json') "[{`"RelativeFileName`":`"OkPlayer-win-Setup.exe`"}]" }; Fails = 'so it would not be uploaded' })) {
        $folder = Join-Path $work ([guid]::NewGuid())
        New-Packages $folder
        & $case.Spoil $folder
        $message = ''
        try { Add-Record $folder } catch { $message = $_.Exception.Message }
        if ($message -like "*$($case.Fails)*" -and -not (Test-Path (Join-Path $folder 'gated-release.json'))) { Write-Host "ok: $($case.Label)" }
        else { Write-Host "FAIL: $($case.Label) - '$message'"; $failures++ }
    }
}
finally {
    $env:GITHUB_OUTPUT = $before
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failures) { throw "$failures test(s) of the gated release failed." }
$global:LASTEXITCODE = 0
Write-Host 'gated release tests passed.'

#requires -Version 7
<#
.SYNOPSIS
  Tie the packages of a Windows Release run to that run, so that exactly what was checked can be published.
.DESCRIPTION
  -Record is the last step of a run that builds and checks packages. It refuses an incomplete set and writes
  gated-release.json next to the packages: the version, the commit, the run, and the SHA-256 of every file.

  -FromRun is what a publishing run does in place of building. It takes the packages of such a run into -Folder and
  refuses them, with the reason, unless
    - the run is one of release-windows.yml, started by hand on main, and is green;
    - its commit is on main;
    - it was made for -Version, and every file is there and is the one that was recorded;
    - no release has the tag v<Version>, and the tag itself is not there or is on that commit.
  It changes nothing on GitHub. The commit goes to the output "commit" of the step.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Folder,
    [Parameter(Mandatory)] [string]$Version,
    [Parameter(Mandatory, ParameterSetName = 'Record')] [switch]$Record,
    [Parameter(Mandatory, ParameterSetName = 'Record')] [string]$Commit,
    [Parameter(Mandatory, ParameterSetName = 'Record')] [string]$Run,
    [Parameter(Mandatory, ParameterSetName = 'Record')] [int]$Attempt,
    [Parameter(Mandatory, ParameterSetName = 'FromRun')] [string]$FromRun,
    [Parameter(Mandatory, ParameterSetName = 'FromRun')] [string]$Repository
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$RecordName = 'gated-release.json'
$Workflow = '.github/workflows/release-windows.yml'

function Get-Sha256([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }

# What a release needs. Velopack uploads what assets.win.json lists, and makes the feed again from the packages.
function Assert-Complete {
    if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$') { throw "'$Version' is not a version." }
    $full = "OkPlayer-$Version-full.nupkg"
    $delta = "OkPlayer-$Version-delta.nupkg"
    $packages = @('OkPlayer-win-Setup.exe', 'OkPlayer-win-Portable.zip', $full, $delta)
    foreach ($name in $packages + 'releases.win.json', 'assets.win.json') {
        $file = Get-Item -LiteralPath (Join-Path $Folder $name) -ErrorAction Ignore
        if (-not $file -or $file.Length -eq 0) { throw "The packages are incomplete: there is no $name." }
    }
    $listed = @((Get-Content -LiteralPath (Join-Path $Folder 'assets.win.json') -Raw | ConvertFrom-Json) | ForEach-Object { $_.RelativeFileName })
    foreach ($name in $packages) { if ($name -notin $listed) { throw "assets.win.json does not list $name, so it would not be uploaded." } }
    foreach ($name in $listed) { if ($name -notin $packages) { throw "assets.win.json also lists $name, which nobody asked for." } }

    $feed = @((Get-Content -LiteralPath (Join-Path $Folder 'releases.win.json') -Raw | ConvertFrom-Json).Assets | Where-Object { $_.Version -eq $Version })
    foreach ($name in $full, $delta) {
        $entry = @($feed | Where-Object { $_.FileName -eq $name })
        if ($entry.Count -ne 1) { throw "releases.win.json lists $name $($entry.Count) times." }
        if ($entry[0].PackageId -ne 'OkPlayer') { throw "$name is a package of '$($entry[0].PackageId)'." }
        if ($entry[0].SHA256 -ne (Get-Sha256 (Join-Path $Folder $name))) { throw "$name is not the file that releases.win.json lists." }
    }
    return $packages + 'releases.win.json', 'assets.win.json'
}

if ($Record) {
    $names = Assert-Complete
    [ordered]@{
        version = $Version
        commit  = $Commit
        run     = $Run
        attempt = $Attempt
        files   = @($names | ForEach-Object { [ordered]@{ name = $_; sha256 = Get-Sha256 (Join-Path $Folder $_) } })
    } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Folder $RecordName)
    Write-Host "Recorded $($names.Count) files of $Version at $Commit"
    return
}

# The answer of the GitHub API, or null when there is no such thing. Any other failure is an error.
function Read-Api([string]$Path) {
    $answer = gh api $Path 2>&1
    if ($LASTEXITCODE -ne 0) {
        if ("$answer" -match 'HTTP 404') { return $null }
        throw "GitHub did not answer ${Path}: $answer"
    }
    return ($answer | Out-String | ConvertFrom-Json)
}

if ($FromRun -notmatch '^\d+$') { throw "'$FromRun' is not the number of a run. It is the last part of the run's address." }
$made = Read-Api "repos/$Repository/actions/runs/$FromRun"
if (-not $made) { throw "There is no run $FromRun in $Repository." }
if (($made.path -replace '@.*$', '') -ne $Workflow) { throw "Run $FromRun is one of $($made.path), not of $Workflow." }
if ($made.event -ne 'workflow_dispatch') { throw "Run $FromRun was started by $($made.event), not by hand." }
if ($made.head_repository.full_name -ne $Repository -or $made.head_branch -ne 'main') { throw "Run $FromRun is from $($made.head_branch) of $($made.head_repository.full_name), not from main." }
if ($made.status -ne 'completed' -or $made.conclusion -ne 'success') { throw "Run $FromRun is not green: $($made.status) $($made.conclusion)." }
$sha = $made.head_sha
$place = Read-Api "repos/$Repository/compare/main...$sha"
if (-not $place -or $place.status -notin 'identical', 'behind') { throw "The commit $sha of run $FromRun is not on main." }

$artifact = "ok-player-windows-installer-$FromRun-$($made.run_attempt)"
$found = @((Read-Api "repos/$Repository/actions/runs/$FromRun/artifacts?per_page=100").artifacts | Where-Object { $_.name -eq $artifact })
if ($found.Count -ne 1) { throw "Run $FromRun left no packages ($artifact). Did it publish, or fail before the end?" }
if ($found[0].expired) { throw "The packages of run $FromRun have expired. Build and check them again." }

$tag = "v$Version"
$reference = Read-Api "repos/$Repository/git/ref/tags/$tag"
if ($reference) {
    $target = $reference.object
    if ($target.type -eq 'tag') { $target = (Read-Api "repos/$Repository/git/tags/$($target.sha)").object }
    if ($target.sha -ne $sha) { throw "The tag $tag is on $($target.sha), but run $FromRun built $sha." }
}
# Drafts have no address by tag, and a draft that is left would stop the upload half way.
$releases = @(gh api --paginate "repos/$Repository/releases?per_page=100" --jq '.[].tag_name')
if ($LASTEXITCODE -ne 0) { throw 'GitHub did not list the releases.' }
if ($releases -ccontains $tag) { throw "There is a release or a draft $tag already." }

if ((Test-Path -LiteralPath $Folder) -and (Get-ChildItem -LiteralPath $Folder -Force)) { throw "$Folder is not empty." }
gh run download $FromRun --repo $Repository --name $artifact --dir $Folder
if ($LASTEXITCODE -ne 0) { throw "The packages of run $FromRun could not be downloaded." }

$file = Join-Path $Folder $RecordName
if (-not (Test-Path -LiteralPath $file)) { throw "Run $FromRun left no $RecordName, so what it checked is not known. Build and check again." }
$notes = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
if ($notes.version -ne $Version) { throw "Run $FromRun is for version $($notes.version), not $Version." }
if ($notes.commit -ne $sha -or $notes.run -ne $FromRun -or $notes.attempt -ne $made.run_attempt) { throw "The packages say they are of run $($notes.run), attempt $($notes.attempt), at $($notes.commit)." }
$names = Assert-Complete
$recorded = @{}
foreach ($entry in $notes.files) { $recorded[$entry.name] = $entry.sha256 }
foreach ($name in $names) {
    if ($recorded[$name] -ne (Get-Sha256 (Join-Path $Folder $name))) { throw "$name is not the file that run $FromRun recorded." }
}
if ($env:GITHUB_OUTPUT) { "commit=$sha" | Add-Content -LiteralPath $env:GITHUB_OUTPUT }
Write-Host "Run $FromRun, attempt $($made.run_attempt): $Version at $sha, $($names.Count) files as they were checked"

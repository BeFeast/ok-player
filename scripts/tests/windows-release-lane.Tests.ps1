#requires -Version 7
<#
Behavioural guard for the versioned Windows release lane (release-windows.yml).

The release lane's install/launch gates were copied from the Windows Installer
lane (windows-package.yml). Copies drift: someone hardens the installer lane's
launch gate and the release lane silently keeps shipping through the weaker
copy. This test extracts each shared gate step from both workflows and fails
on any difference, and asserts the release lane's structural safety rules:
dispatch-only triggering, and publishing that takes the packages of a checked
run and builds nothing. What such a run has to be is tested in
gated-windows-release.Tests.ps1.
#>
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$installerLane = Get-Content -Raw (Join-Path $root '.github/workflows/windows-package.yml')
$releaseLane = Get-Content -Raw (Join-Path $root '.github/workflows/release-windows.yml')

function Get-Step {
  param([string]$Yaml, [string]$Name)
  # A step body runs from its "- name:" line to the next "- name:" at the same
  # list level (6 spaces in both these files), the next job or end of file.
  $pattern = "(?ms)^      - name: $([regex]::Escape($Name))\r?\n(.*?)(?=^      - |^  \S|\z)"
  $m = [regex]::Match($Yaml, $pattern)
  if (-not $m.Success) { throw "Step '$Name' not found" }
  # Normalize line endings and trailing whitespace so only content differences
  # count, then drop trailing comment/blank lines - they document the NEXT
  # step and legitimately differ between the two lanes.
  $lines = [System.Collections.Generic.List[string]](($m.Groups[1].Value -split "\r?\n" | ForEach-Object { $_.TrimEnd() }))
  while ($lines.Count -gt 0 -and ($lines[-1] -eq '' -or $lines[-1].TrimStart().StartsWith('#'))) {
    $lines.RemoveAt($lines.Count - 1)
  }
  return ($lines -join "`n").Trim()
}

$sharedGates = @(
  'Assert the shipping installer artifacts exist',
  'Install the packaged application',
  'Assert the installed tree is complete',
  'Assert the bundled libmpv is the pinned build',
  'Assert the bundled ffmpeg is the pinned build and runs',
  'Assert the bundled yt-dlp runs',
  'Assert the bundled Deno runs',
  'Arm crash-dump collection for the installed app',
  'Launch the installed application',
  "Collect the installed app's own diagnostics"
)

foreach ($gate in $sharedGates) {
  $a = Get-Step -Yaml $installerLane -Name $gate
  $b = Get-Step -Yaml $releaseLane -Name $gate
  if ($a -ne $b) {
    Write-Host "--- installer lane ---`n$a`n--- release lane ---`n$b"
    throw "Gate step '$gate' has drifted between windows-package.yml and release-windows.yml"
  }
}
Write-Host "ok: all $($sharedGates.Count) shared gate steps are identical across the two lanes"

# The release lane must be dispatch-only: a push- or PR-triggered release lane
# could publish from unreviewed refs.
$onBlock = [regex]::Match($releaseLane, '(?ms)^on:\r?\n(.*?)(?=^\S)').Groups[1].Value
foreach ($trigger in @('push:', 'pull_request:', 'schedule:')) {
  if ($onBlock -match [regex]::Escape($trigger)) { throw "release-windows.yml must not trigger on $trigger" }
}
if ($onBlock -notmatch 'workflow_dispatch:') { throw 'release-windows.yml lost its workflow_dispatch trigger' }
Write-Host 'ok: release lane is dispatch-only'

function Get-Job([string]$Name) {
  $m = [regex]::Match($releaseLane, "(?ms)^  $([regex]::Escape($Name)):\r?\n(.*?)(?=^  \S|\z)")
  if (-not $m.Success) { throw "Job '$Name' not found" }
  return ($m.Groups[1].Value -split "\r?\n" | Where-Object { -not $_.TrimStart().StartsWith('#') }) -join "`n" # what is said is not done
}
$gateJob = Get-Job 'windows-release'
$publishJob = Get-Job 'publish'
$publishName = 'Publish the versioned release (tag v<version>, channel win)'

# One run either builds and checks, or takes the packages of a run that did.
if ($gateJob -notmatch "(?m)^    if: inputs\.from-run == ''\r?$") { throw 'The building job must not run with from-run' }
if ($publishJob -notmatch "(?m)^    if: inputs\.from-run != ''\r?$") { throw 'The publishing job must only run with from-run' }
foreach ($forbidden in @('build-velopack', 'vpk pack', 'dotnet publish', 'dotnet build', 'cargo', 'fetch-')) {
  if ($publishJob -match [regex]::Escape($forbidden)) { throw "Found '$forbidden' in the publishing job - it must upload the checked packages, never build" }
}
foreach ($forbidden in @('vpk upload', 'upload github', 'contents: write', 'gh release')) {
  if ($gateJob -match [regex]::Escape($forbidden)) { throw "Found '$forbidden' in the building job - it must not be able to publish" }
}
if ($releaseLane -notmatch '(?ms)^permissions:\r?\n  contents: read\r?\n\r?\n') { throw 'Only the publishing job may write to the repository' }

# publish: true without from-run must end before anything else happens.
$firstGate = [regex]::Match($gateJob, '(?m)^      - (?:name|uses): (.+?)\r?$').Groups[1].Value
if ($firstGate -ne 'Refuse to publish what this run would build') { throw "The building job starts with '$firstGate'" }
$buildGuard = Get-Step -Yaml $gateJob -Name $firstGate
if ($buildGuard -notmatch 'if:\s*inputs\.publish\s*==\s*true' -or $buildGuard -notmatch 'run: throw ') { throw 'The building job must refuse publish: true' }

# Publication must be pinned to main: a dispatch from a feature branch with
# publish:true would publish by unreviewed code.
$firstPublish = [regex]::Match($publishJob, '(?m)^      - (?:name|uses): (.+?)\r?$').Groups[1].Value
if ($firstPublish -ne 'Refuse to publish from a non-main ref') { throw "The publishing job starts with '$firstPublish'" }
$refGuard = Get-Step -Yaml $publishJob -Name $firstPublish
if ($refGuard -notmatch [regex]::Escape("github.ref != 'refs/heads/main'")) { throw 'Ref guard does not compare against refs/heads/main' }
if ($refGuard -notmatch 'inputs\.publish\s*==\s*true' -or $refGuard -notmatch 'run: throw ') { throw 'Ref guard must refuse publishing runs' }

$publishStep = Get-Step -Yaml $publishJob -Name $publishName
if ($publishStep -notmatch 'if:\s*inputs\.publish\s*==\s*true') { throw 'Publish step is not gated on inputs.publish' }
if ($publishStep -notmatch '--targetCommitish \$env:COMMIT ' -or $publishStep -notmatch 'COMMIT: \$\{\{ steps\.checked\.outputs\.commit \}\}') { throw 'The tag must go on the commit of the checked run' }
if ([regex]::Matches($publishStep, '\$vpk upload github').Count -ne 1 -or [regex]::Matches($publishJob, '\$vpk upload github').Count -ne 1) { throw 'Only the publish step may upload, once' }
$takeIdx = $publishJob.IndexOf('- name: Take the packages of the checked run')
if ($takeIdx -lt 0 -or $takeIdx -gt $publishJob.IndexOf("- name: $publishName")) { throw 'The packages must be taken before they are published' }
Write-Host 'ok: publishing takes the packages of a checked run, on its commit, and builds nothing'

# The packages are recorded and kept only when every gate has passed.
$lastGate = $gateJob.IndexOf('- name: Launch the installed application')
foreach ($name in 'Record what was checked', 'Keep the checked packages') {
  if ($gateJob.IndexOf("- name: $name") -lt $lastGate -or $lastGate -lt 0) { throw "'$name' must come after the gates" }
  if ((Get-Step -Yaml $gateJob -Name $name) -match '(?m)^\s*(if|continue-on-error):') { throw "'$name' must not run after a failed gate" }
}
Write-Host 'ok: only a run that passed every gate leaves packages'

# Execute the scripts of the steps that hand arguments to a script, against
# stubs that write down what they got - the first live dispatch failed exactly
# here (array splatting bound the literal '-Version' as the version value).
function Get-Script([string]$Yaml, [string]$Name) {
  $step = Get-Step -Yaml $Yaml -Name $Name
  $m = [regex]::Match($step, '(?s)\brun: (?:\|\n)?(.+)$')
  if (-not $m.Success) { throw "Step '$Name' has no run script" }
  return $m.Groups[1].Value
}
$sandbox = Join-Path ([System.IO.Path]::GetTempPath()) ("okp-release-lane-test-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force -Path (Join-Path $sandbox 'installer'), (Join-Path $sandbox 'scripts') | Out-Null
@'
param([string]$Version, [switch]$Publish, [switch]$DownloadPrior)
"$Version|$($Publish.IsPresent)|$($DownloadPrior.IsPresent)" | Set-Content -Path (Join-Path $PSScriptRoot '..' 'bound.txt')
'@ | Set-Content -Path (Join-Path $sandbox 'installer' 'build-velopack.ps1')
$parameters = [regex]::Match((Get-Content -Raw (Join-Path $root 'scripts/gated-windows-release.ps1')), '(?ms)^\[CmdletBinding\(\)\]\r?\nparam\(.*?^\)').Value
if (-not $parameters) { throw 'gated-windows-release.ps1 has no parameters to bind' }
"$parameters`n" + @'
"$($PSCmdlet.ParameterSetName)|$Folder|$Version|$Commit|$Run|$Attempt|$FromRun|$Repository" | Set-Content -Path (Join-Path $PSScriptRoot '..' 'bound.txt')
'@ | Set-Content -Path (Join-Path $sandbox 'scripts' 'gated-windows-release.ps1')

$values = @{ VERSION = '9.9.9-test.1'; FROM_RUN = '4711'; GITHUB_SHA = 'abc'; GITHUB_RUN_ID = '42'; GITHUB_RUN_ATTEMPT = '3'; GITHUB_REPOSITORY = 'o/r' }
$kept = @{}
foreach ($name in $values.Keys) { $kept[$name] = [Environment]::GetEnvironmentVariable($name); [Environment]::SetEnvironmentVariable($name, $values[$name]) }
Push-Location $sandbox
try {
  foreach ($case in @(
      @{ Job = $gateJob; Step = 'Build the Velopack installer'; Want = '9.9.9-test.1|False|True' },
      @{ Job = $gateJob; Step = 'Record what was checked'; Want = 'Record|artifacts/releases|9.9.9-test.1|abc|42|3||' },
      @{ Job = $publishJob; Step = 'Take the packages of the checked run'; Want = 'FromRun|artifacts/releases|9.9.9-test.1|||0|4711|o/r' })) {
    Remove-Item 'bound.txt' -ErrorAction SilentlyContinue
    Invoke-Expression (Get-Script -Yaml $case.Job -Name $case.Step)
    $bound = (Get-Content 'bound.txt').Trim()
    if ($bound -ne $case.Want) { throw "'$($case.Step)' bound '$bound', want '$($case.Want)'" }
  }
} finally {
  Pop-Location
  foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $kept[$name]) }
  Remove-Item -Recurse -Force $sandbox -ErrorAction SilentlyContinue
}
Write-Host 'ok: the steps hand their arguments over by name, and every build fetches the published release for the delta'

# Execute the publish step's feed-run discovery filter construction against
# real jq: inline quote-escaping once garbled this argument silently and the
# first publishing run failed AFTER a successful upload (run 30272655758).
$filterLine = [regex]::Match($publishStep, '\$feedRunFilter = (.+)')
if (-not $filterLine.Success) { throw 'Publish step no longer builds $feedRunFilter' }
$dispatchedAfter = '2026-07-27T14:00:00.0000000Z'
$feedRunFilter = Invoke-Expression $filterLine.Groups[1].Value
$fixture = '[{"databaseId":11,"createdAt":"2026-07-27T13:59:59Z"},{"databaseId":22,"createdAt":"2026-07-27T14:01:00Z"}]'
$selected = ($fixture | jq $feedRunFilter) 2>&1
if ($LASTEXITCODE -ne 0) { throw "jq rejected the constructed discovery filter: $selected" }
if ("$selected" -ne '22') { throw "discovery filter selected '$selected' from the fixture, want the post-dispatch run 22" }
$none = ('[{"databaseId":11,"createdAt":"2026-07-27T13:59:59Z"}]' | jq $feedRunFilter)
if ("$none" -ne 'null') { throw "discovery filter matched a pre-dispatch run: $none" }
Write-Host 'ok: feed-run discovery filter parses and selects only runs created after the dispatch'

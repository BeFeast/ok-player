#requires -Version 7
<#
.SYNOPSIS
  Run the Recycle Bin tests that change the settings of Windows, each in a process of its own.
.DESCRIPTION
  For a throwaway machine only (CI=true). Makes a small virtual disk for the tests that need a drive of their own, takes
  a picture of every window that a test brings up and closes it with "no".

  Three things hold a file that would be lost: Recycle looks at it before the shell is called, it looks once more and
  reads the flags when the shell is about to delete it, and Windows asks. -Without takes some of them out, to see that
  the others hold, or that the tests fail when nothing does.
.PARAMETER Without
  nothing: the code as it is.
  first-look: the look right before the deletion has to hold every file alone.
  first-look-and-question: the same, and Windows would not even ask.
  every-look-and-question: a file larger than the bin must be lost.
  every-answer: with no bin the file must be lost.
#>
param(
  [Parameter(Mandatory)] [string]$Out,
  [ValidateSet('nothing', 'first-look', 'first-look-and-question', 'every-look-and-question', 'every-answer')]
  [string]$Without = 'nothing'
)
$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true') { throw 'This changes the settings of the Recycle Bin, so it runs in CI only.' }
$root = Split-Path $PSScriptRoot
$project = Join-Path $root 'tests/OkPlayer.Tests/OkPlayer.Tests.csproj'
$source = Join-Path $root 'src/OkPlayer.App/Services/RecycleBin.cs'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

$disk = Join-Path $env:RUNNER_TEMP 'trash-check.vhdx'
@("create vdisk file=`"$disk`" maximum=256 type=expandable", 'attach vdisk', 'create partition primary',
  'format fs=ntfs quick label=trash', 'assign letter=T') | Set-Content "$disk.txt"
diskpart /s "$disk.txt" | Out-File (Join-Path $Out 'diskpart.txt')
if (-not (Test-Path 'T:\')) { throw 'The virtual disk was not made.' }
$env:OKP_THROWAWAY_WINDOWS = '1'
$env:OKP_TRASH_DRIVE = 'T:\'

# A question of Windows would hold a test up for ever.
$watcher = Start-ThreadJob -ArgumentList $Out {
  param($Out)
  Add-Type -AssemblyName System.Drawing, System.Windows.Forms
  Add-Type -Namespace Watch -Name Win -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string kind, string title);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int size);
'@
  $number = 0
  $known = $null # what the machine shows already is not ours
  while ($true) {
    $now = @()
    foreach ($kind in '#32770', 'OperationStatusWindow') {
      $window = [IntPtr]::Zero
      while (($window = [Watch.Win]::FindWindowEx(0, $window, $kind, [NullString]::Value)) -ne [IntPtr]::Zero) {
        if (-not [Watch.Win]::IsWindowVisible($window)) { continue }
        $now += $window
        if ($null -eq $known -or $window -in $known) { continue }
        $title = [Text.StringBuilder]::new(256)
        [Watch.Win]::GetWindowText($window, $title, 256) | Out-Null
        $number++
        $area = [System.Windows.Forms.SystemInformation]::VirtualScreen
        $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
        [System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
        $image.Save((Join-Path $Out "window-$number.png"))
        "$([DateTime]::UtcNow.ToString('HH:mm:ss')) $kind '$title'" | Add-Content (Join-Path $Out 'windows.txt')
        [Watch.Win]::PostMessage($window, 0x10, 0, 0) | Out-Null
      }
    }
    if ($null -eq $known) { $known = $now }
    Start-Sleep -Milliseconds 400
  }
}

function Invoke-Test([string]$Name, [string]$Bin, [string]$Log) {
  $text = dotnet vstest (Join-Path $Bin 'OkPlayer.Tests.dll') "--TestCaseFilter:FullyQualifiedName=OkPlayer.Tests.RecycleBinSettingsTests.$Name" '--logger:console;verbosity=detailed' 2>&1 | Out-String
  "===== $Name`n$text" | Add-Content (Join-Path $Out $Log)
  if ($text -notmatch 'Total tests: 1') { return 'not run' }
  $text -match '(?m)^\s*Passed: 1' ? 'passed' : 'failed'
}

function Build([string]$To) {
  dotnet build $project -c Release -o $To -nologo -v quiet
  if ($LASTEXITCODE) { throw "The build failed ($LASTEXITCODE)." }
}

$tests = [regex]::Matches((Get-Content (Join-Path $root 'tests/OkPlayer.Tests/RecycleBinSettingsTests.cs') -Raw),
  '\[ThrowawayWindowsFact\]\s+public (?:async Task|void) (\w+)') | ForEach-Object { $_.Groups[1].Value }
# What to take out, and which tests must fail then. $null is every test, and none may fail.
$first = 'place is null || !HistoryTrash.MayStillGo(facts, expected)', 'place is null'
$second = ' && mayGo(); }', '; }'
$question = ' | FOF_WANTNUKEWARNING', ''
$answer = 'return _recycles ? S_OK : E_ABORT;', 'return S_OK;'
$edits, $lost = switch ($Without) {
  'nothing' { @(), $null }
  'first-look' { @(, $first), $null }
  'first-look-and-question' { @($first, $question), $null }
  'every-look-and-question' { @($first, $second, $question), @('AFileLargerThanTheBin_IsNotLost_WhenTheCallerDidNotLook') }
  'every-answer' { @($first, $answer), @('ABinThatIsOff_LosesNothing_WhenTheCallerDidNotLook', 'ABinSwitchedOffByAPolicy_LosesNothing', 'ADriveThatCannotHaveABin_LosesNothing') }
}
$text = Get-Content $source -Raw
$changed = $text
foreach ($edit in $edits) {
  if (-not $changed.Contains($edit[0])) { throw "'$($edit[0])' was not found in RecycleBin.cs." }
  $changed = $changed.Replace($edit[0], $edit[1])
}
$bin = Join-Path $env:RUNNER_TEMP 'trash-tests'
try {
  Set-Content $source $changed -NoNewline
  Build $bin
} finally { Set-Content $source $text -NoNewline }

$windows = Join-Path $Out 'windows.txt'
$rows = foreach ($test in ($null -eq $lost ? $tests : $lost)) {
  $before = (Test-Path $windows) ? @(Get-Content $windows).Count : 0
  $result = Invoke-Test $test $bin 'tests.txt'
  Start-Sleep -Milliseconds 500 # the watcher looks every 400
  $asked = ((Test-Path $windows) ? @(Get-Content $windows).Count : 0) - $before
  [pscustomobject]@{ Without = $Without; Test = $test; Result = $result; Windows = $asked }
}
$watcher | Stop-Job
Receive-Job $watcher -ErrorAction Continue

$rows | Format-Table -AutoSize | Out-String -Width 200 | Tee-Object (Join-Path $Out 'results.txt') | Write-Host
if ($env:GITHUB_STEP_SUMMARY) {
  @('| Without | Test | Result | Windows shown |', '|---|---|---|---|') + ($rows | ForEach-Object { "| $($_.Without) | $($_.Test) | $($_.Result) | $($_.Windows) |" }) | Add-Content $env:GITHUB_STEP_SUMMARY
}
$wrong = @($rows | Where-Object { $_.Result -ne ($null -eq $lost ? 'passed' : 'failed') -or $_.Windows })
foreach ($row in $wrong) { Write-Host "::error::$($row.Test), without ${Without}: $($row.Result), $($row.Windows) window(s) of Windows" }
if ($wrong) { exit 1 }
exit 0

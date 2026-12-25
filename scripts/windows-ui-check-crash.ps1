#requires -Version 7
<#
.SYNOPSIS
  Write down what a crash dump of the app says: the exceptions XAML has put away, and the stacks.
.DESCRIPTION
  XAML ends the process with 0xC000027B and keeps the real reasons, the "stowed" exceptions, in the dump alone. This
  reads each with the debugger of the Windows SDK and the public symbols of Microsoft.
#>
param([Parameter(Mandatory)] [string]$Dumps, [Parameter(Mandatory)] [string]$App, [Parameter(Mandatory)] [string]$Out)
$ErrorActionPreference = 'Stop'
$debugger = "${env:ProgramFiles(x86)}\Windows Kits\10\Debuggers\x64\cdb.exe"
$symbols = "$(Split-Path (Resolve-Path $App));srv*$env:TEMP\symbols*https://msdl.microsoft.com/download/symbols"
foreach ($dump in Get-ChildItem $Dumps -Filter *.dmp -ErrorAction Ignore | Sort-Object LastWriteTime | Select-Object -First 2) {
  $report = Join-Path $Out "crash-$($dump.BaseName).txt"
  if (-not (Test-Path $debugger)) { "There is no debugger here; the dump is kept." | Set-Content $report; continue }
  $ask = { param([string]$What) & $debugger -z $dump.FullName -y $symbols -c "$What; q" 2>&1 | Out-String }
  $text = & $ask '.exr -1; !analyze -v; .ecxr; k 60'
  $text | Set-Content $report
  $code, $list, $count = 'ExceptionCode: ([0-9a-f]+)', 'Parameter\[0\]: ([0-9a-f]+)', 'Parameter\[1\]: ([0-9a-f]+)' |
    ForEach-Object { [regex]::Match($text, $_).Groups[1].Value }
  if ($code -eq 'c000027b' -and $list) {
    # STOWED_EXCEPTION_INFORMATION_V2: the result at 8, the size and number of the addresses at 18 and 1c, they at 20.
    $each = 0..([Math]::Min([Convert]::ToInt32($count, 16), 8) - 1) | ForEach-Object {
      $one = 'poi(0x{0}+0x{1:x})' -f $list, ($_ * 8)
      ".echo; .echo ==== stowed exception $_; !error dwo($one+8); dps poi($one+20) L?dwo($one+1c)"
    }
    & $ask ($each -join '; ') | Add-Content $report
  }
  Write-Host "::group::$($report | Split-Path -Leaf)"
  Get-Content $report | Select-Object -Last 160
  Write-Host '::endgroup::'
}

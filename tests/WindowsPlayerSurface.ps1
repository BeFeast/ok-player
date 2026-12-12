# Run in the test app's desktop session on Welcome. Width/height are physical window pixels.
# This test never opens media, uses the global keyboard/mouse or reads history titles.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [ValidateRange(0, 3)][int]$ExpectedCards,
    [int]$Width,
    [int]$Height
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
if (($Width -gt 0) -ne ($Height -gt 0)) { throw 'Provide both Width and Height.' }
$app = Get-Process -Id $ProcessId
if ($app.ProcessName -ne 'OkPlayer' -or $app.SessionId -ne (Get-Process -Id $PID).SessionId) {
    throw 'Expected an OkPlayer process in the current session.'
}
$deadline = [DateTime]::UtcNow.AddSeconds(15)
while ($app.HasExited -or !$app.MainWindowHandle -or $app.MainWindowHandle -eq [IntPtr]::Zero) {
    if ($app.HasExited -or [DateTime]::UtcNow -ge $deadline) { throw 'No OK Player window.' }
    Start-Sleep -Milliseconds 100
    $app.Refresh()
}
$window = [System.Windows.Automation.AutomationElement]::FromHandle($app.MainWindowHandle)
if ($window.Current.ProcessId -ne $ProcessId) { throw 'Unexpected window owner.' }

function Find-PlayerButtons([string]$Id) {
    $condition = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
    return $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
}

function Get-PlayerButton([string]$Id, [int]$Index = 0) {
    $timeout = [DateTime]::UtcNow.AddSeconds(8)
    do {
        $button = @(Find-PlayerButtons $Id)[$Index]
        if ($button -and $button.Current.IsEnabled -and !$button.Current.IsOffscreen) {
            $rect = $button.Current.BoundingRectangle
            if ($rect.Width -gt 0 -and $rect.Height -gt 0 -and $window.Current.BoundingRectangle.Contains($rect)) {
                $null = $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                return $button
            }
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $timeout)
    throw "Missing, clipped or disabled button $Id ($Index)."
}

function Invoke-PlayerButton($Button) {
    $Button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}

$original = $window.Current.BoundingRectangle
$resize = $null
try {
    if ($Width -gt 0) {
        $resize = $window.GetCurrentPattern([System.Windows.Automation.TransformPattern]::Pattern)
        if (!$resize.CanResize) { throw 'Restore the test window before requesting a size.' }
        $resize.Resize($Width, $Height)
        Start-Sleep -Milliseconds 300
        $bounds = $window.Current.BoundingRectangle
        if ([Math]::Abs($bounds.Width - $Width) -gt 1 -or [Math]::Abs($bounds.Height - $Height) -gt 1) {
            throw "Window constrained to $($bounds.Width) x $($bounds.Height). Check display scaling."
        }
    }
    $file = (Get-PlayerButton OpenFile).Current.BoundingRectangle
    $url = (Get-PlayerButton OpenUrl).Current.BoundingRectangle
    $history = Get-PlayerButton OpenHistory
    if ($file.Right -gt $url.Left -or [Math]::Abs($file.Top - $url.Top) -gt 2) {
        throw 'Open File and Open URL must be adjacent.'
    }
    if ($PSBoundParameters.ContainsKey('ExpectedCards')) {
        $primary = @(Find-PlayerButtons ContinuePrimary)
        $secondary = @(Find-PlayerButtons ContinueSecondary)
        if ($primary.Count -ne [Math]::Min(1, $ExpectedCards) -or $secondary.Count -ne [Math]::Max(0, $ExpectedCards - 1)) {
            throw 'Unexpected number of recent cards.'
        }
        if ($ExpectedCards -gt 0) {
            $lead = (Get-PlayerButton ContinuePrimary).Current.BoundingRectangle
            if ($lead.Bottom -gt $file.Top) { throw 'Lead card overlaps open actions.' }
            $bottom = $lead.Top - 2
            for ($i = 0; $i -lt $secondary.Count; $i++) {
                $tile = (Get-PlayerButton ContinueSecondary $i).Current.BoundingRectangle
                if ($tile.Left -lt $lead.Right -or $tile.Top -lt $bottom -or $tile.Bottom -gt $lead.Bottom + 2) {
                    throw 'Secondary cards overlap or fall outside the shelf.'
                }
                $bottom = $tile.Bottom
            }
        }
    }
    Invoke-PlayerButton $history
    Invoke-PlayerButton (Get-PlayerButton HistoryBack)
    $null = Get-PlayerButton OpenFile
    Write-Output 'PASS Welcome actions and History round trip'
} finally {
    if ($resize -and $resize.CanResize) { $resize.Resize($original.Width, $original.Height) }
}

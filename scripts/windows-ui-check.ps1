#requires -Version 7
<#
.SYNOPSIS
  Walk the windows and menus of the built Windows app on a real desktop, and keep a picture of each.
.DESCRIPTION
  Drives the app as a viewer would, by the names and roles UI Automation reports and by the keyboard. Every step
  checks a state; a step that fails is written down with a picture and the element tree, and the rest go on. The
  script ends with an error when any step failed.

  It makes its own films, songs and profile. The profile is the real one of the account it runs under, which is
  DELETED first, so it runs on a throwaway machine only (CI=true, or -ThrowAwayProfile).
.EXAMPLE
  ./scripts/windows-ui-check.ps1 -App artifacts/ui-check-app/OkPlayer.exe -Out artifacts/ui-check
#>
param(
  [Parameter(Mandatory)] [string]$App,
  [Parameter(Mandatory)] [string]$Out,
  # Only the scenarios with these names (wildcards allowed).
  [string[]]$Only = @('*'),
  [switch]$ThrowAwayProfile
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $IsWindows) { throw 'This runs on Windows.' }
if ($env:CI -ne 'true' -and -not $ThrowAwayProfile) {
  throw 'This deletes the OK Player profile of this account. Pass -ThrowAwayProfile to allow it.'
}

$App = (Resolve-Path $App).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$Profiles = Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'OkPlayer'
$LocalData = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'OkPlayer'
$Media = Join-Path $env:PUBLIC 'Videos\UI check'

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing, System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class Desk
{
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct MouseInput { public int X, Y; public uint Data, Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Sequential)] struct KeyInput { public ushort Key, Scan; public uint Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Explicit)] struct Union { [FieldOffset(0)] public MouseInput Mouse; [FieldOffset(0)] public KeyInput Keyboard; }
    [StructLayout(LayoutKind.Sequential)] struct Input { public uint Type; public Union U; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct DevMode
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string DeviceName;
        public ushort SpecVersion, DriverVersion, Size, DriverExtra; public uint Fields;
        public int PositionX, PositionY; public uint Orientation, FixedOutput;
        public short Color, Duplex, YResolution, TTOption, Collate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string FormName;
        public ushort LogPixels; public uint BitsPerPel, PelsWidth, PelsHeight, DisplayFlags, DisplayFrequency;
        public uint ICMMethod, ICMIntent, MediaType, DitherType, Reserved1, Reserved2, PanningWidth, PanningHeight;
    }
    delegate bool EnumProc(IntPtr window, IntPtr state);

    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc proc, IntPtr state);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder name, int size);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int size);
    [DllImport("user32.dll")] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int w, int h, uint flags);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr w, IntPtr l);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr window, int attribute, out Rect rect, int size);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool EnumDisplaySettings(string device, int mode, ref DevMode settings);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int ChangeDisplaySettings(ref DevMode settings, int flags);

    public static string ClassOf(IntPtr window) { var s = new StringBuilder(256); GetClassName(window, s, 256); return s.ToString(); }
    public static string TitleOf(IntPtr window) { var s = new StringBuilder(512); GetWindowText(window, s, 512); return s.ToString(); }

    public static IntPtr[] WindowsOf(int process)
    {
        var found = new List<IntPtr>();
        EnumWindows((window, _) =>
        {
            GetWindowThreadProcessId(window, out uint owner);
            if (owner == process && IsWindowVisible(window)) found.Add(window);
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }

    /// <summary>The frame as it is drawn, without the invisible border that can be dragged.</summary>
    public static Rect FrameOf(IntPtr window) { DwmGetWindowAttribute(window, 9, out Rect rect, 16); return rect; }

    public static void Key(ushort key, bool up, bool extended)
    {
        var input = new Input { Type = 1 };
        input.U.Keyboard = new KeyInput { Key = key, Flags = (up ? 2u : 0u) | (extended ? 1u : 0u) };
        if (SendInput(1, new[] { input }, Marshal.SizeOf<Input>()) != 1) throw new InvalidOperationException("The key was not taken.");
    }

    public static void Mouse(uint flags)
    {
        var input = new Input { Type = 0 };
        input.U.Mouse = new MouseInput { Flags = flags };
        if (SendInput(1, new[] { input }, Marshal.SizeOf<Input>()) != 1) throw new InvalidOperationException("The click was not taken.");
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct HighContrast { public int Size, Flags; public IntPtr Scheme; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SystemParametersInfo(uint action, uint parameter, ref HighContrast value, uint how);
    [DllImport("user32.dll")] public static extern uint GetSysColor(int index);

    /// <summary>Switches the high contrast of Windows, and says whether it is on now.</summary>
    public static bool SetHighContrast(bool on)
    {
        var value = new HighContrast { Size = Marshal.SizeOf<HighContrast>(), Flags = on ? 1 : 0, Scheme = Marshal.StringToHGlobalUni("High Contrast Black") }; // never freed: the script ends soon
        SystemParametersInfo(0x43, (uint)value.Size, ref value, 3);
        var now = new HighContrast { Size = Marshal.SizeOf<HighContrast>() };
        SystemParametersInfo(0x42, (uint)now.Size, ref now, 0);
        return (now.Flags & 1) != 0;
    }

    public static string Resolution(uint width, uint height)
    {
        var mode = new DevMode { Size = (ushort)Marshal.SizeOf<DevMode>() };
        for (int i = 0; EnumDisplaySettings(null, i, ref mode); i++)
            if (mode.PelsWidth == width && mode.PelsHeight == height)
                return "asked for " + width + "x" + height + ", answer " + ChangeDisplaySettings(ref mode, 0);
        return "no mode " + width + "x" + height;
    }
}
'@

$UIA = [System.Windows.Automation.AutomationElement]
$Descendants = [System.Windows.Automation.TreeScope]::Descendants

# --- the journal -------------------------------------------------------------------------------------------------
$Journal = [System.Collections.Generic.List[object]]::new()
$Scenario = ''
$Pictures = 0
$LastPicture = ''
$Player = $null
$MainWindow = [IntPtr]::Zero

function Write-Line([string]$Text) {
  $line = '{0:HH:mm:ss} {1}' -f [DateTime]::UtcNow, $Text
  Write-Host $line
  Add-Content (Join-Path $Out 'journal.txt') $line
}

function Step([string]$What, [scriptblock]$Do) {
  $watch = [Diagnostics.Stopwatch]::StartNew()
  $why = ''
  $script:LastPicture = ''
  try { & $Do | Out-Null } catch { $why = $_.Exception.Message -replace '\s+', ' '; $at = $_.InvocationInfo.ScriptLineNumber }
  if ($why) {
    $why = "$why (line $at)"
    try { Save-Picture "FAILED $What" -Screen; Save-Tree "FAILED $What" } catch { Write-Line "  no picture: $($_.Exception.Message)" }
  }
  $Journal.Add([pscustomobject]@{ Scenario = $Scenario; Step = $What; Result = ($why ? 'failed' : 'passed'); Why = $why; Picture = $LastPicture })
  Write-Line ('{0} {1} | {2} ({3:n1} s){4}' -f ($why ? 'FAIL' : 'ok  '), $Scenario, $What, $watch.Elapsed.TotalSeconds, ($why ? ": $why" : ''))
}

# What this machine cannot show. Neither passed nor failed, and said so in the summary.
function Skip([string]$What, [string]$Why) {
  $Journal.Add([pscustomobject]@{ Scenario = $Scenario; Step = $What; Result = 'not checked'; Why = $Why; Picture = '' })
  Write-Line "SKIP $Scenario | ${What}: $Why"
}

function Assert($Condition, [string]$Message) { if (-not $Condition) { throw $Message } }

function Wait-For([string]$What, [scriptblock]$Look, [double]$Seconds = 10) {
  $until = [DateTime]::UtcNow.AddSeconds($Seconds)
  while ($true) {
    $found = $null
    try { $found = & $Look } catch [System.Windows.Automation.ElementNotAvailableException] { }
    if ($found) { return $found }
    if ($Player -and $Player.HasExited) { throw "The player has ended by itself (0x$('{0:X8}' -f $Player.ExitCode)) while waiting for $What" }
    if ([DateTime]::UtcNow -gt $until) { throw "Not within $Seconds s: $What" }
    Start-Sleep -Milliseconds 150
  }
}

# --- pictures ----------------------------------------------------------------------------------------------------
function Get-PictureName([string]$What, [string]$Extension) {
  $script:Pictures++
  '{0:000}-{1}-{2}.{3}' -f $script:Pictures, $Scenario, (($What -replace '[^\w]+', '-').Trim('-')), $Extension
}

function Save-Picture([string]$What, [IntPtr]$Window = [IntPtr]::Zero, [switch]$Screen) {
  Start-Sleep -Milliseconds 500 # let an animation end
  $all = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $area = $all
  if (-not $Screen) {
    if ($Window -eq [IntPtr]::Zero) { $Window = Get-MainWindow }
    $frame = [Desk]::FrameOf($Window)
    $area = [System.Drawing.Rectangle]::Intersect($all,
      [System.Drawing.Rectangle]::FromLTRB($frame.Left, $frame.Top, $frame.Right, $frame.Bottom))
  }
  $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
  $graphics = [System.Drawing.Graphics]::FromImage($image)
  try {
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $script:LastPicture = Get-PictureName $What 'png'
    $image.Save((Join-Path $Out $script:LastPicture), [System.Drawing.Imaging.ImageFormat]::Png)
  } finally { $graphics.Dispose(); $image.Dispose() }
}

function Save-Tree([string]$What) {
  $lines = foreach ($window in [Desk]::WindowsOf($Player.Id)) {
    "== $([Desk]::ClassOf($window)) '$([Desk]::TitleOf($window))'"
    try { Get-Lines $UIA::FromHandle($window) 1 } catch { "  (gone: $($_.Exception.Message))" }
  }
  $lines | Set-Content (Join-Path $Out ((Get-PictureName $What 'txt')))
}

function Get-Lines($Element, [int]$Depth) {
  $info = $Element.Current
  $box = $info.BoundingRectangle
  '{0}{1} "{2}" #{3} [{4}]{5}{6}{7}' -f ('  ' * $Depth), ($info.ControlType.ProgrammaticName -replace 'ControlType.', ''),
    $info.Name, $info.AutomationId, ($box.IsEmpty ? 'nowhere' : ('{0:0},{1:0} {2:0}x{3:0}' -f $box.X, $box.Y, $box.Width, $box.Height)),
    ($info.IsEnabled ? '' : ' disabled'), ($info.IsOffscreen ? ' offscreen' : ''), ($info.HasKeyboardFocus ? ' FOCUS' : '')
  if ($Depth -gt 40) { return }
  $child = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetFirstChild($Element)
  while ($child) {
    try { Get-Lines $child ($Depth + 1) } catch { }
    $child = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetNextSibling($child)
  }
}

# --- the app -----------------------------------------------------------------------------------------------------
function Get-AppWindows {
  if ($null -eq $Player) { return @() }
  @([Desk]::WindowsOf($Player.Id) | Where-Object { [Desk]::ClassOf($_) -eq 'WinUIDesktopWin32WindowClass' })
}

function Get-MainWindow {
  $script:MainWindow
}

function Start-Player([string[]]$Arguments = @(), [string]$Folder = $Media) {
  $start = [Diagnostics.ProcessStartInfo]::new($App)
  foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
  $start.WorkingDirectory = $Folder
  $start.UseShellExecute = $false
  $script:Player = [Diagnostics.Process]::Start($start)
  $script:MainWindow = Wait-For 'the window of the player' {
    if ($Player.HasExited) { throw "The player ended with code $($Player.ExitCode)." }
    Get-AppWindows | Select-Object -First 1
  } 60
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Start-Sleep -Seconds 2
}

function Stop-Player {
  if ($Player -and -not $Player.HasExited) {
    foreach ($window in Get-AppWindows) { [Desk]::PostMessage($window, 0x10, 0, 0) | Out-Null }
    if (-not $Player.WaitForExit(8000)) { Write-Line 'NOTE the player did not end within 8 s of closing its windows' }
  }
  Get-Process OkPlayer -ErrorAction Ignore | Stop-Process -Force
  Start-Sleep -Milliseconds 500
}

function Scenario([string]$Name, [scriptblock]$Do) {
  if (-not ($Only | Where-Object { $Name -like $_ })) { return }
  $script:Scenario = $Name
  Write-Line "---- $Name"
  try { & $Do } catch {
    $Journal.Add([pscustomobject]@{ Scenario = $Name; Step = '(the scenario itself)'; Result = 'failed'; Why = $_.Exception.Message; Picture = '' })
    Write-Line "FAIL $Name | (the scenario itself): $($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))"
    try { Save-Picture 'FAILED scenario' -Screen } catch { }
  } finally {
    Stop-Player
    $log = Get-ChildItem (Join-Path $LocalData 'logs') -File -ErrorAction Ignore
    if ($log) {
      $kept = New-Item -ItemType Directory -Force (Join-Path $Out "logs/$Name")
      $log | Move-Item -Destination $kept -Force -ErrorAction Ignore
    }
  }
}

# --- finding and using elements ----------------------------------------------------------------------------------
$ByName = [System.Windows.Automation.AutomationElement]::NameProperty
$ByType = [System.Windows.Automation.AutomationElement]::ControlTypeProperty

# Every element that is on show, in one window or in all of the player's (a menu may have a window of its own).
function Find-All([string]$Name, [string]$Type, [IntPtr]$Window = [IntPtr]::Zero) {
  $conditions = @()
  if ($Type) { $conditions += [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::$Type) }
  if ($Name -and $Name -notmatch '\*') { $conditions += [System.Windows.Automation.PropertyCondition]::new($ByName, $Name) }
  $condition = switch ($conditions.Count) {
    0 { [System.Windows.Automation.Condition]::TrueCondition }
    1 { $conditions[0] }
    default { [System.Windows.Automation.AndCondition]::new([System.Windows.Automation.Condition[]]$conditions) }
  }
  $seen = @{}
  foreach ($handle in ($Window -eq [IntPtr]::Zero ? [Desk]::WindowsOf($Player.Id) : @($Window))) {
    try { $found = $UIA::FromHandle($handle).FindAll($Descendants, $condition) } catch { continue }
    foreach ($element in $found) {
      try {
        if ($Name -and $element.Current.Name -notlike $Name) { continue }
        $id = $element.GetRuntimeId() -join '.'
        if ($seen[$id]) { continue }
        $seen[$id] = $true
        $element
      } catch [System.Windows.Automation.ElementNotAvailableException] { }
    }
  }
}

function Find([string]$Name, [string]$Type, [IntPtr]$Window = [IntPtr]::Zero, [double]$Seconds = 10) {
  Wait-For "$Type '$Name'" { Find-All $Name $Type $Window | Select-Object -First 1 } $Seconds
}

function Test-Shown([string]$Name, [string]$Type, [IntPtr]$Window = [IntPtr]::Zero) { [bool](Find-All $Name $Type $Window) }

function Wait-Gone([string]$Name, [string]$Type, [double]$Seconds = 10) {
  Wait-For "$Type '$Name' to be gone" { -not (Test-Shown $Name $Type) } $Seconds | Out-Null
}

function Press($Element) { $Element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke() }

function Get-Focus {
  $focus = $UIA::FocusedElement
  if ($focus -and $focus.Current.ProcessId -eq $Player.Id) { $focus }
}

function Wait-Focus([string]$Name, [double]$Seconds = 5) {
  try { Wait-For "the focus on '$Name'" { $focus = Get-Focus; $focus -and $focus.Current.Name -like $Name } $Seconds | Out-Null }
  catch { $focus = Get-Focus; throw "The focus is on '$($focus ? $focus.Current.Name : 'nothing')' and not on '$Name'." }
}

$Codes = @{ Tab = 9; Enter = 13; Esc = 27; Menu = 0x5D; F10 = 0x79; Left = 0x25; Right = 0x27; Space = 0x20; Shift = 0x10; Ctrl = 0x11; Down = 0x28; Up = 0x26; Home = 0x24; End = 0x23 }
$Extended = 0x5D, 0x28, 0x26, 0x25, 0x27, 0x24, 0x23
function Send-Key([string]$Chord) {
  $keys = @($Chord -split '\+' | ForEach-Object { $Codes.ContainsKey($_) ? $Codes[$_] : [int][char]$_.ToUpperInvariant() })
  foreach ($key in $keys) { [Desk]::Key($key, $false, $key -in $Extended) }
  [array]::Reverse($keys)
  foreach ($key in $keys) { [Desk]::Key($key, $true, $key -in $Extended) }
  Start-Sleep -Milliseconds 200
}

function Open-ByRightClick($Element) {
  $box = $Element.Current.BoundingRectangle
  [Desk]::SetCursorPos([int]($box.X + $box.Width / 2), [int]($box.Y + $box.Height / 2)) | Out-Null
  Start-Sleep -Milliseconds 150
  [Desk]::Mouse(0x8); [Desk]::Mouse(0x10)
}

function Get-MenuTexts { @(Find-All '' 'MenuItem' | ForEach-Object { $_.Current.Name }) }

function Assert-Menu([string[]]$Expected) {
  Wait-For 'a menu' { Test-Shown '' 'MenuItem' } 5 | Out-Null
  Start-Sleep -Milliseconds 300
  $texts = Get-MenuTexts
  Assert (($texts -join '|') -eq ($Expected -join '|')) "The menu has '$($texts -join ', ')' and not '$($Expected -join ', ')'."
}

function Close-Menu { Send-Key 'Esc'; Wait-Gone '' 'MenuItem' 5 }

function Set-Size([IntPtr]$Window, [int]$Width, [int]$Height) {
  # 0x14: keep the order, do not activate
  [Desk]::SetWindowPos($Window, 0, 40, 40, $Width, $Height, 0x14) | Out-Null
  Start-Sleep -Milliseconds 700
}

# Another window of the player, by its title, in front.
function Wait-Window([string]$Title) {
  $window = Wait-For "the window '$Title'" { Get-AppWindows | Where-Object { [Desk]::TitleOf($_) -like $Title -and $_ -ne $MainWindow } | Select-Object -First 1 } 15
  [Desk]::SetForegroundWindow($window) | Out-Null
  Start-Sleep -Milliseconds 800
  $window
}

function Close-Window([IntPtr]$Window) {
  $title = [Desk]::TitleOf($Window)
  [Desk]::PostMessage($Window, 0x10, 0, 0) | Out-Null
  Wait-For "'$title' to close" { $Window -notin (Get-AppWindows) } 10 | Out-Null
}

# Buttons a screen reader has no words for: noted, not failed.
function Write-Nameless([string]$Where, [IntPtr]$Window) {
  $count = @(Find-All '' 'Button' $Window | Where-Object { -not $_.Current.Name -and -not $_.Current.IsOffscreen }).Count
  if ($count) { Write-Line "NOTE ${Where}: $count button(s) without a name" }
}

function Select-Page([string]$Name, [IntPtr]$Window) {
  $element = Wait-For "the page '$Name'" { Find-All $Name 'Text' $Window | Where-Object {
      [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($_).Current.ControlType -eq [System.Windows.Automation.ControlType]::ListItem
    } | Select-Object -First 1 }
  $item = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($element)
  $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
  Start-Sleep -Milliseconds 500
}

function Read-Logs {
  $files = Get-ChildItem (Join-Path $LocalData 'logs') -Filter '*.log' -ErrorAction Ignore | Sort-Object LastWriteTime
  ($files | ForEach-Object {
      $stream = [IO.File]::Open($_.FullName, 'Open', 'Read', 'ReadWrite') # the player has it open
      try { [IO.StreamReader]::new($stream).ReadToEnd() } finally { $stream.Dispose() }
    }) -join "`n"
}

# Whether the player can play here at all: 'ready', or why not.
function Get-Engine {
  $line = Wait-For 'the outcome of the start of the engine' {
    (Read-Logs) -split "`n" | Where-Object { $_ -match 'render init: done|engine init failure handled' } | Select-Object -First 1
  } 30
  $line -match 'render init: done' ? 'ready' : ($line -replace '^.*engine init failure handled: ', '').Trim()
}

# --- colours ------------------------------------------------------------------------------------------------------
# What is on the screen in a rectangle: how many pixels have a colour of their own, the strongest of them, and how far
# apart the darkest and the lightest are.
function Get-Look([System.Windows.Rect]$Box) {
  $area = [System.Drawing.Rectangle]::new([int]$Box.X, [int]$Box.Y, [Math]::Max(1, [int]$Box.Width), [Math]::Max(1, [int]$Box.Height))
  $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
  $graphics = [System.Drawing.Graphics]::FromImage($image)
  try {
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $coloured = 0; $most = -1; $strongest = ''; $low = 255; $high = 0
    for ($y = 0; $y -lt $area.Height; $y++) {
      for ($x = 0; $x -lt $area.Width; $x++) {
        $c = $image.GetPixel($x, $y)
        $r = [int]$c.R; $g = [int]$c.G; $b = [int]$c.B
        $span = [Math]::Max($r, [Math]::Max($g, $b)) - [Math]::Min($r, [Math]::Min($g, $b))
        if ($span -gt 70) { $coloured++ }
        if ($span -gt $most) { $most = $span; $strongest = '{0:X2}{1:X2}{2:X2}' -f $r, $g, $b }
        $light = [int](0.3 * $r + 0.59 * $g + 0.11 * $b)
        $low = [Math]::Min($low, $light); $high = [Math]::Max($high, $light)
      }
    }
    [pscustomobject]@{ Coloured = $coloured; Strongest = $strongest; Contrast = $high - $low }
  } finally { $graphics.Dispose(); $image.Dispose() }
}

function Get-Luminance([System.Drawing.Color]$Color) {
  $parts = foreach ($part in $Color.R, $Color.G, $Color.B) {
    $c = $part / 255
    $c -le 0.03928 ? $c / 12.92 : [Math]::Pow(($c + 0.055) / 1.055, 2.4)
  }
  0.2126 * $parts[0] + 0.7152 * $parts[1] + 0.0722 * $parts[2]
}

# The contrast of a label with what is behind it, as WCAG counts it: the most frequent colour in the button is the ground,
# and the one farthest from it is the text, whose edges are blended.
function Get-Contrast($Element, [int]$Inset = 5) {
  $box = $Element.Current.BoundingRectangle
  $area = [System.Drawing.Rectangle]::new([int]$box.X + $Inset, [int]$box.Y + $Inset, [int]$box.Width - 2 * $Inset, [int]$box.Height - 2 * $Inset)
  $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
  $graphics = [System.Drawing.Graphics]::FromImage($image)
  try {
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $count = @{}
    for ($y = 0; $y -lt $area.Height; $y++) { for ($x = 0; $x -lt $area.Width; $x++) { $count[$image.GetPixel($x, $y).ToArgb()]++ } }
  } finally { $graphics.Dispose(); $image.Dispose() }
  $ground = [System.Drawing.Color]::FromArgb(($count.GetEnumerator() | Sort-Object Value | Select-Object -Last 1).Key)
  $behind = Get-Luminance $ground
  $best = [pscustomobject]@{ Ratio = 1.0; Text = $ground; Ground = $ground }
  foreach ($argb in $count.Keys) {
    $color = [System.Drawing.Color]::FromArgb($argb)
    $light = Get-Luminance $color
    $ratio = ([Math]::Max($light, $behind) + 0.05) / ([Math]::Min($light, $behind) + 0.05)
    if ($ratio -gt $best.Ratio) { $best = [pscustomobject]@{ Ratio = $ratio; Text = $color; Ground = $ground } }
  }
  $best
}

function Find-Id([string]$Id, [IntPtr]$Window) {
  $condition = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
  Wait-For "the element $Id" { $UIA::FromHandle($Window).FindFirst($Descendants, $condition) }
}

function Get-Part($Element, [double]$Width) { # its left end
  $box = $Element.Current.BoundingRectangle
  [System.Windows.Rect]::new($box.X, $box.Y, [Math]::Min($Width, $box.Width), $box.Height)
}

function Assert-Caption([string]$Where, [IntPtr]$Window) {
  [Desk]::SetForegroundWindow($Window) | Out-Null
  [Desk]::SetCursorPos(5, 1000) | Out-Null
  Start-Sleep -Milliseconds 600
  foreach ($button in 'Minimize', 'Maximize', 'Close') {
    $element = Find-All $button 'Button' $Window | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -First 1
    $look = Get-Look $element.Current.BoundingRectangle
    Write-Line "  $Where, ${button}: contrast $($look.Contrast)"
    Assert ($look.Contrast -gt 90) "The button $button of $Where can hardly be seen (contrast $($look.Contrast) of 255)."
  }
}

# --- films, songs and the profile --------------------------------------------------------------------------------
$Films = 'Harbor Lights', 'The Long Way North', 'Paper Boats', 'Salt and Cedar', 'Night Ferry', 'A Quiet Orchard',
  'Signal Hill', 'Glass Mountain', 'The Cartographer', 'Winter Garden', 'Blue Hour', 'Low Tide', 'Copper Sky', 'Old Bridge'
$OnlineUrl = 'https://www.youtube.com/watch?v=okplayertst'

function New-Media {
  if (Test-Path $Media) { return }
  $filmFolder = New-Item -ItemType Directory -Force (Join-Path $Media 'Films')
  $songFolder = New-Item -ItemType Directory -Force (Join-Path $Media 'Music\Evening Tide')
  $ffmpeg = Join-Path (Split-Path $App) 'ffmpeg.exe'
  # The arguments in one text, parted by spaces, and the paths after it: PowerShell would tear "-c:v" apart.
  function Invoke-Ffmpeg([string]$Arguments, [string[]]$More) {
    $all = @('-hide_banner', '-loglevel', 'error', '-y') + ($Arguments -split ' ') + $More
    & $ffmpeg $all
    if ($LASTEXITCODE) { throw "ffmpeg ended with $LASTEXITCODE." }
  }

  # One film with two sound tracks and two subtitle tracks; the others are copies of it.
  $subtitle = Join-Path $filmFolder "$($Films[0]).srt"
  "1`n00:00:01,000 --> 00:10:00,000`nA line of the subtitles`n" | Set-Content $subtitle
  $film = Join-Path $filmFolder "$($Films[0]).mkv"
  Push-Location $filmFolder # so that no path is among the arguments that are split
  Copy-Item $subtitle sub.srt
  Invoke-Ffmpeg ('-f lavfi -i testsrc2=size=1280x720:rate=5 -f lavfi -i sine=440 -f lavfi -i sine=660 -i sub.srt -i sub.srt ' +
    '-map 0:v -map 1:a -map 2:a -map 3 -map 4 -t 600 -c:v libx264 -preset ultrafast -crf 40 -c:a aac -b:a 32k -c:s srt ' +
    '-metadata:s:a:0 language=eng -metadata:s:a:1 language=fra -metadata:s:s:0 language=eng -metadata:s:s:1 language=fra') $film
  Remove-Item sub.srt, $subtitle
  Pop-Location
  foreach ($name in $Films | Select-Object -Skip 1) { Copy-Item $film (Join-Path $filmFolder "$name.mkv") }

  # Pictures that can be told apart.
  for ($i = 0; $i -lt $Films.Count; $i++) {
    $hue = [int]($i * 360 / $Films.Count)
    Invoke-Ffmpeg ('-f lavfi -i gradients=size=640x360:c0=0x204080:c1=0xE09050:x0=0:y0=0:x1=640:y1=360:duration=1:rate=1 ' +
      "-vf hue=h=$hue -frames:v 1") (Join-Path $Media "poster-$i.jpg")
  }
  $cover = Join-Path $Media 'poster-3.jpg'
  $number = 0
  foreach ($title in 'First Light', 'Slow Water', 'Evening Tide') {
    $number++
    Invoke-Ffmpeg "-f lavfi -i sine=$(300 + 60 * $number) -i" @($cover, '-map', '0:a', '-map', '1:v', '-t', '120', '-c:a', 'libmp3lame',
      '-b:a', '64k', '-c:v', 'mjpeg', '-disposition:v', 'attached_pic', '-id3v2_version', '3', '-metadata', "title=$title",
      '-metadata', 'artist=The Harbor Trio', '-metadata', 'album=Evening Tide', '-metadata', "track=$number",
      (Join-Path $songFolder "0$number $title.mp3"))
  }
  0..19 | ForEach-Object { '[{0:00}:{1:00}.00]Line {2} of the song, sung slowly' -f [Math]::Floor($_ * 6 / 60), ($_ * 6 % 60), ($_ + 1) } |
    Set-Content (Join-Path $songFolder '01 First Light.lrc')
}

function Get-FilmPath([string]$Name) { Join-Path $Media "Films\$Name.mkv" }

# The newest is the first film; then the online video; then the other films. Its last entry is a file that is gone.
function New-Profile([string]$Theme = 'Light', [switch]$NoHistory, [string]$Keybindings = '') {
  Stop-Player
  foreach ($folder in $Profiles, $LocalData) { if (Test-Path $folder) { Remove-Item $folder -Recurse -Force } }
  $posters = New-Item -ItemType Directory -Force (Join-Path $Profiles 'posters')
  $settings = [ordered]@{ version = 2; appearance = @{ theme = $Theme }; updates = @{ auto_check = $false } }
  if ($Keybindings) { $settings.advanced = @{ keybindings = $Keybindings } }
  $settings | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'settings.json')
  @{ folders = @(Join-Path $Media 'Music') } | ConvertTo-Json | Set-Content (Join-Path $Profiles 'music-folders.json')
  if ($NoHistory) { return }

  $history = [ordered]@{}
  $now = [DateTime]::UtcNow
  $entry = {
    param($Key, $Title, $Minutes, $Place, $Finished, $Picture)
    $poster = Join-Path $posters "ui-check-$Picture.jpg"
    Copy-Item (Join-Path $Media "poster-$Picture.jpg") $poster -Force
    $history[$Key] = [ordered]@{ Position = $Place; Duration = 600; Finished = $Finished
      LastOpenedUtc = $now.AddMinutes(-$Minutes).ToString('o'); Title = $Title; PosterPath = $poster; Bookmarks = @(); UserChapters = @() }
  }
  for ($i = 0; $i -lt $Films.Count; $i++) {
    $finished = $i -eq 3
    & $entry (Get-FilmPath $Films[$i]) $Films[$i] ($i -eq 0 ? 5 : 60 * $i * $i) ($finished ? 0 : 120 + 20 * $i) $finished $i
    if ($i -eq 0) { & $entry $OnlineUrl 'A walk by the sea' 30 200 $false 7 }
  }
  & $entry (Join-Path $Media 'Films\Moved Away.mkv') 'Moved Away' 20000 300 $false 5
  $history | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'history.json')
}

function Read-History { Get-Content (Join-Path $Profiles 'history.json') -Raw | ConvertFrom-Json -AsHashtable }

# --- the run ---------------------------------------------------------------------------------------------------
Write-Line "Windows $([Environment]::OSVersion.Version), app $((Get-Item $App).VersionInfo.ProductVersion)"
Write-Line "Screen: $([Desk]::Resolution(1920, 1080)); now $([System.Windows.Forms.SystemInformation]::VirtualScreen)"
# Nothing the player does here may reach a server.
New-NetFirewallRule -DisplayName 'OK Player UI check' -Direction Outbound -Program $App -Action Block | Out-Null
New-Media
$FilmMenu = 'Resume', 'Play from start', 'Show in History', 'Remove from history'
$OnlineMenu = 'Resume', 'Play from start', 'Save Video…', 'Show in History', 'Remove from history'

Scenario 'first-run' {
  New-Profile -NoHistory
  Start-Player
  Step 'the player opens with the first-run page' {
    Save-Tree 'first run'
    Save-Picture 'first run'
    Find 'Welcome to OK Player' 'Text' | Out-Null
  }
  Write-Line "The engine: $(Get-Engine)"
  Step 'the ways to open something are there' {
    foreach ($name in 'Open file', 'Open URL', 'Music', 'Jellyfin', 'YouTube') { Find $name 'Button' -Seconds 3 | Out-Null }
  }
  Step 'Tab goes through them in the order they are read in' {
    $order = @(foreach ($press in 1..14) { Send-Key 'Tab'; $focus = Get-Focus; $focus ? $focus.Current.Name : '-' })
    Write-Line "  Tab: $($order -join ' > ')"
    $wanted = 'Open file', 'Open URL', 'Music', 'Jellyfin', 'YouTube'
    $met = @($order | Where-Object { $_ -in $wanted } | Select-Object -Unique)
    Assert (($met -join '|') -eq ($wanted -join '|')) "Tab went through '$($met -join ', ')'."
  }
  Step 'Open URL opens its dialog, and Esc closes it' {
    Press (Find 'Open URL' 'Button')
    Find 'Cancel' 'Button' | Out-Null
    Save-Picture 'Open URL'
    Send-Key 'Esc'
    Wait-Gone 'Cancel' 'Button'
  }
  Step 'the page in a narrow window' { Set-Size $MainWindow 760 700; Save-Picture 'first run 760x700'; Find 'YouTube' 'Button' | Out-Null }
  Stop-Player
  New-Profile -NoHistory -Theme 'Dark'
  Start-Player
  Step 'the page in the dark theme' { Find 'Welcome to OK Player' 'Text' | Out-Null; Save-Picture 'first run dark' }
}

# As a viewer starts it, on a machine that may have no OpenGL.
Scenario 'stays-open' {
  New-Profile
  Start-Player
  Step 'the player is still there after a minute of use, and says why nothing plays' {
    $until = [DateTime]::UtcNow.AddSeconds(65)
    while ([DateTime]::UtcNow -lt $until) {
      Press (Find 'History' 'Button')
      Find 'Show as list' 'Button' | Out-Null
      Start-Sleep -Seconds 2
      Press (Find 'Home' 'Button')
      Find '+* more' 'Button' | Out-Null
      Start-Sleep -Seconds 2
    }
    if ((Get-Engine) -ne 'ready') { Find "This machine's graphics driver*" 'Text' | Out-Null }
    Save-Picture 'after a minute'
  }
}

Scenario 'home-menu' {
  New-Profile
  Start-Player
  Step 'Home lists what was watched' {
    Save-Tree 'Home'
    Save-Picture 'Home'
    Find "Resume, $($Films[0])" 'Button' | Out-Null
    Find 'A walk by the sea*' 'Button' | Out-Null
  }
  Write-Nameless 'Home' $MainWindow
  foreach ($key in 'Menu', 'Shift+F10') {
    Step "$key on the first card" {
      (Find "Resume, $($Films[0])" 'Button').SetFocus()
      Send-Key $key
      Assert-Menu $FilmMenu
      Save-Picture "first card by $key"
      Close-Menu
      Wait-Focus "Resume, $($Films[0])"
    }
    Step "$key on a card under Recent" {
      (Find "$($Films[1])*" 'Button').SetFocus()
      Send-Key $key
      Assert-Menu $FilmMenu
      Save-Picture "Recent by $key"
      Close-Menu
      Wait-Focus "$($Films[1])*"
    }
  }
  Step 'a right-click on the first card' {
    Open-ByRightClick (Find $Films[0] 'Text')
    Assert-Menu $FilmMenu
    Save-Picture 'first card by right-click'
    Close-Menu
  }
  Step 'the button with three dots on the first card' {
    Press (Find "More actions, $($Films[0])" 'Button')
    Assert-Menu $FilmMenu
    Save-Picture 'first card by its button'
    Close-Menu
  }
  Step 'a right-click on a card under Recent' {
    Open-ByRightClick (Find "$($Films[1])*" 'Button')
    Assert-Menu $FilmMenu
    Save-Picture 'Recent by right-click'
    Close-Menu
  }
  Step 'an online video can be saved from its menu' {
    Open-ByRightClick (Find 'A walk by the sea*' 'Button')
    Assert-Menu $OnlineMenu
    Save-Picture 'online video by right-click'
    Close-Menu
  }
  Step 'the list behind "+N more" opens' {
    Press (Find '+* more' 'Button')
    Find 'MORE RECENT' 'Text' | Out-Null
    Save-Picture 'more recent'
    Save-Tree 'more recent'
  }
  foreach ($way in 'right-click', 'Menu', 'Shift+F10') {
    Step "$way on a row behind `"+N more`"" {
      if (-not (Test-Shown 'MORE RECENT' 'Text')) { Press (Find '+* more' 'Button'); Find 'MORE RECENT' 'Text' | Out-Null }
      $row = Find "$($Films[6])*" 'Button'
      if ($way -eq 'right-click') { Open-ByRightClick $row } else { $row.SetFocus(); Send-Key $way }
      Assert-Menu $FilmMenu
      Save-Picture "a row of more by $way"
      Close-Menu
      Assert (Test-Shown 'MORE RECENT' 'Text') 'Esc closed the list together with the menu.'
    }
  }
  Step 'Home in a narrow window' {
    Send-Key 'Esc'
    Set-Size $MainWindow 760 700
    Save-Picture 'Home 760x700'
    Find '+* more' 'Button' | Out-Null
  }
}

function Remove-ByMenu { Press (Find 'Remove from history' 'MenuItem') }

Scenario 'home-remove' {
  New-Profile
  Start-Player
  Step 'Remove a card under Recent: the next one gets the focus' {
    (Find "$($Films[1])*" 'Button').SetFocus()
    Send-Key 'Menu'
    Remove-ByMenu
    Wait-Gone "$($Films[1])*" 'Button'
    Save-Picture 'after Remove under Recent'
    Wait-Focus "$($Films[2])*"
  }
  Step 'its file is still there, and its entry is not' {
    Assert (Test-Path (Get-FilmPath $Films[1])) 'The film was deleted.'
    Wait-For 'the entry to leave history.json' { -not (Read-History).ContainsKey((Get-FilmPath $Films[1])) } 5 | Out-Null
  }
  Step 'Remove the first card: the next one takes its place and the focus' {
    (Find "Resume, $($Films[0])" 'Button').SetFocus()
    Send-Key 'Shift+F10'
    Remove-ByMenu
    Wait-Gone "Resume, $($Films[0])" 'Button'
    Save-Picture 'after Remove of the first card'
    Wait-Focus 'Resume, A walk by the sea'
    Assert (Test-Path (Get-FilmPath $Films[0])) 'The film was deleted.'
  }
  Step 'Remove a row behind "+N more": the next row gets the focus' {
    Press (Find '+* more' 'Button')
    Find 'MORE RECENT' 'Text' | Out-Null
    (Find "$($Films[7])*" 'Button').SetFocus()
    Send-Key 'Menu'
    Remove-ByMenu
    Wait-Gone "$($Films[7])*" 'Button'
    Save-Picture 'after Remove of a row of more'
    Wait-Focus "$($Films[8])*"
    Assert (Test-Path (Get-FilmPath $Films[7])) 'The film was deleted.'
  }
  Step 'a history that is in use is not changed' {
    Send-Key 'Esc'
    $before = Get-Content (Join-Path $Profiles 'history.json') -Raw
    $held = [IO.File]::Open((Join-Path $Profiles 'history.json'), 'Open', 'Read', 'None')
    try {
      (Find "$($Films[2])*" 'Button').SetFocus()
      Send-Key 'Menu'
      Remove-ByMenu
      Find 'Not removed: the history could not be saved. Try again' 'Text' -Seconds 6 | Out-Null
      Save-Picture 'Remove while the history is in use'
      Find "$($Films[2])*" 'Button' | Out-Null
    } finally { $held.Dispose() }
    Assert ((Get-Content (Join-Path $Profiles 'history.json') -Raw) -eq $before) 'history.json has changed.'
  }
}

Scenario 'show-in-history' {
  New-Profile
  Start-Player
  $far = $Films[8] # behind "+N more" on Home, and below the edge of the list in History
  foreach ($layout in 'list', 'grid') {
    Step "Show in History, as a $layout" {
      Press (Find '+* more' 'Button')
      (Find "$far*" 'Button').SetFocus()
      Send-Key 'Menu'
      Press (Find 'Show in History' 'MenuItem')
      Find "Show as $layout" 'Button' | Out-Null
      Wait-Focus "More, $far"
      Start-Sleep -Milliseconds 500
      Save-Picture "shown in History as a $layout"
      Save-Tree "shown in History as a $layout"
      $box = (Find "More, $far" 'Button').Current.BoundingRectangle
      $frame = [Desk]::FrameOf($MainWindow)
      Assert (-not (Get-Focus).Current.IsOffscreen -and $box.Top -gt $frame.Top + 60 -and $box.Bottom -lt $frame.Bottom - 40) "The row is at $box, out of sight."
      Assert ((Find "Show as $layout" 'Button').Current.ItemStatus -eq 'Selected') "History is not shown as a $layout."
    }
    if ($layout -eq 'list') {
      Step 'History as a grid, and back to Home' {
        Press (Find 'Show as grid' 'Button')
        Start-Sleep -Milliseconds 500
        Save-Picture 'History as a grid'
        Press (Find 'Home' 'Button')
        Find '+* more' 'Button' | Out-Null
      }
    }
  }
  Write-Nameless 'History' $MainWindow
  Step 'a file that is gone can be found or removed' {
    Press (Find 'Show missing 1' 'Button')
    Find 'Find Moved Away' 'Button' | Out-Null
    Save-Picture 'missing as a grid'
    Press (Find 'Show as list' 'Button')
    Find 'Find Moved Away' 'Button' | Out-Null
    Save-Picture 'missing as a list'
  }
  Step 'History in a narrow window' {
    Press (Find 'Show all' 'Button')
    Set-Size $MainWindow 760 700
    Save-Picture 'History 760x700 as a list'
    Press (Find 'Show as grid' 'Button')
    Start-Sleep -Milliseconds 500
    Save-Picture 'History 760x700 as a grid'
  }
}

# The filter that is on, as a screen reader hears it.
function Get-Filter {
  (Find-All 'Show *' 'Button' $MainWindow | Where-Object { $_.Current.ItemStatus -eq 'Selected' -and $_.Current.Name -notmatch '^Show as' } |
    ForEach-Object { $_.Current.Name }) -join ', '
}

function Set-Search([string]$Text) {
  $box = Wait-For 'the search box of History' { Find-All '' 'Edit' $MainWindow | Select-Object -First 1 }
  $box.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($Text)
  Start-Sleep -Milliseconds 500
}

$Filters = 'Show all', 'Show videos', 'Show YouTube', 'Show audio', 'Show finished', 'Show missing 1'

Scenario 'history-filters' {
  New-Profile
  Start-Player
  Press (Find 'History' 'Button')
  Step 'the filters are there, and all is listed' {
    foreach ($name in $Filters) { Find $name 'Button' | Out-Null }
    Assert ((Get-Filter) -eq 'Show all') "The filter that is on: '$(Get-Filter)'."
    Save-Picture 'filters'
  }
  Step 'Left and Right go from filter to filter, and Space chooses' {
    (Find 'Show all' 'Button').SetFocus()
    foreach ($name in $Filters | Select-Object -Skip 1) { Send-Key 'Right'; Wait-Focus $name 2 }
    Send-Key 'Right'; Wait-Focus 'Show missing 1' 2
    Send-Key 'Left'; Wait-Focus 'Show finished' 2
    Save-Picture 'the focus on a filter'
    Assert ((Get-Filter) -eq 'Show all') 'An arrow alone has chosen a filter.'
    Send-Key 'Space'
    Wait-For 'Finished to be on' { (Get-Filter) -eq 'Show finished' } 3 | Out-Null
    Find "More, $($Films[3])" 'Button' | Out-Null
    Assert (-not (Test-Shown "More, $($Films[0])" 'Button')) 'A film that is not finished is listed.'
    Save-Picture 'Finished'
  }
  Step 'YouTube lists the online video alone' {
    Press (Find 'Show YouTube' 'Button')
    Wait-For 'one entry' { @(Find-All 'More, *' 'Button' $MainWindow).Count -eq 1 } 5 | Out-Null
    Find 'More, A walk by the sea' 'Button' | Out-Null
    Save-Picture 'YouTube'
  }
  Step 'a filter without entries says so and leads back' {
    Press (Find 'Show audio' 'Button')
    Find 'No audio' 'Text' | Out-Null
    Save-Picture 'No audio'
    Press (Find-All 'Show all' 'Button' | Select-Object -Last 1)
    Wait-For 'All to be on' { (Get-Filter) -eq 'Show all' } 3 | Out-Null
    Wait-Focus 'Show all'
  }
  Step 'the search looks at the whole path' {
    Set-Search 'UI check\Films'
    Find '* results' 'Text' | Out-Null
    Save-Picture 'search by the path'
    Assert (-not (Test-Shown 'More, A walk by the sea' 'Button')) 'The online video is not in that folder.'
  }
  Step 'a search without results can be cleared, under a filter as well' {
    Press (Find 'Show finished' 'Button')
    Set-Search 'nothing like this'
    Find 'No matches' 'Text' | Out-Null
    Save-Picture 'No matches under a filter'
    Find 'Show all' 'Button' | Out-Null
    Press (Find-All 'Clear search' 'Button' | Select-Object -Last 1)
    Find "More, $($Films[3])" 'Button' | Out-Null
    Assert ((Get-Filter) -eq 'Show finished') 'The filter went with the search.'
  }
  Step 'the filters in a narrow window' {
    Press (Find 'Show all' 'Button')
    Set-Size $MainWindow 760 700
    Save-Picture 'filters 760x700'
    Set-Size $MainWindow 500 700
    Save-Picture 'filters 500x700'
    foreach ($name in $Filters) { Assert (-not (Find $name 'Button').Current.IsOffscreen) "'$name' cannot be seen." }
  }
  Stop-Player
  New-Profile
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  Set-ItemProperty $access TextScaleFactor 200 -Type DWord
  try {
    Start-Player
    Step 'Home and the filters with text twice as large' {
      Save-Picture 'Home with large text'
      Press (Find 'History' 'Button')
      Find 'Show missing 1' 'Button' | Out-Null
      Save-Picture 'filters with large text'
      Set-Size $MainWindow 760 700
      Save-Picture 'filters with large text 760x700'
      foreach ($name in $Filters) { Assert (-not (Find $name 'Button').Current.IsOffscreen) "'$name' cannot be seen." }
    }
  } finally { Remove-ItemProperty $access TextScaleFactor }
}

Scenario 'history-trash' {
  New-Profile
  Start-Player
  $name = $Films[1]
  $film = Get-FilmPath $name
  $beside = [IO.Path]::ChangeExtension($film, '.srt')
  Set-Content $beside 'subtitles'
  Press (Find 'History' 'Button')
  $ask = {
    $more = Find "More, $name" 'Button'
    $more.SetFocus()
    Press $more
    Press (Find 'Move to Trash…' 'MenuItem')
    Find "Move *$name.mkv* to Trash?" '' | Out-Null
  }
  Step 'an online video has no Move to Trash' {
    Press (Find 'More, A walk by the sea' 'Button')
    Find 'Remove from history' 'MenuItem' | Out-Null
    Assert (-not (Test-Shown 'Move to Trash…' 'MenuItem')) 'It is offered.'
    Close-Menu
  }
  Step 'Move to Trash asks first, and Enter means Cancel' {
    & $ask
    Wait-Focus 'Cancel'
    Save-Picture 'Move to Trash'
    Save-Tree 'Move to Trash'
    Send-Key 'Enter'
    Wait-Gone 'Cancel' 'Button'
    Assert (Test-Path $film) 'The film is gone.'
    Find "More, $name" 'Button' | Out-Null
  }
  Step 'the question in a narrow window' {
    Set-Size $MainWindow 760 700
    & $ask
    Save-Picture 'Move to Trash 760x700'
    Send-Key 'Esc'
    Wait-Gone 'Cancel' 'Button'
    Assert (Test-Path $film) 'The film is gone.'
  }
  Step 'Move to Trash moves the film and drops its entry' {
    & $ask
    Press (Find 'Move to Trash' 'Button')
    Find 'Moved to Trash and removed from history' 'Text' | Out-Null
    Save-Picture 'after Move to Trash'
    Wait-Gone "More, $name" 'Button'
    $focus = Get-Focus
    Write-Line "  the focus is on '$($focus ? $focus.Current.Name : 'nothing')' afterwards"
    Assert (-not (Test-Path $film)) 'The film is still in its folder.'
    Assert (Test-Path $beside) 'The subtitles beside it are gone.'
    Wait-For 'the entry to leave history.json' { -not (Read-History).ContainsKey($film) } 5 | Out-Null
  }
  Step 'the film can be restored from the Recycle Bin' {
    $folder = Split-Path $film
    $item = (New-Object -ComObject Shell.Application).NameSpace(10).Items() | Where-Object {
      $_.ExtendedProperty('System.Recycle.DeletedFrom') -eq $folder -and $_.Name -like "$name*" } | Select-Object -First 1
    Assert $item 'The Recycle Bin does not list it.'
    $item.InvokeVerb('undelete')
    Wait-For 'the film to come back' { Test-Path $film } 10 | Out-Null
  }
}

Scenario 'second-start' {
  New-Profile
  Start-Player
  $engine = Get-Engine
  $first = $Player.Id
  $place = Join-Path $Media 'Films'
  foreach ($arguments in @("$($Films[4]).mkv"), @('--resume', '90', '--sub', '2', '--audio', '2', "$($Films[5]).mkv")) {
    Step "OkPlayer.exe $($arguments -join ' '), from the folder of the film" {
      $start = [Diagnostics.ProcessStartInfo]::new($App)
      foreach ($argument in $arguments) { $start.ArgumentList.Add($argument) }
      $start.WorkingDirectory = $place
      $start.UseShellExecute = $false
      $known = ([regex]::Matches((Read-Logs), 'redirect completed')).Count
      $second = [Diagnostics.Process]::Start($start)
      Assert $second.WaitForExit(20000) 'The second start did not end.'
      Wait-For 'the name of the film to be handed over' { ([regex]::Matches((Read-Logs), 'redirect completed')).Count -gt $known } 20 | Out-Null
      Wait-For 'one process of the player' { @(Get-Process OkPlayer -ErrorAction Ignore).Count -eq 1 } 10 | Out-Null
      Assert ((Get-Process OkPlayer).Id -eq $first) 'The first player is gone.'
      Assert (@(Get-AppWindows).Count -eq 1) "There are $(@(Get-AppWindows).Count) windows."
      Save-Picture "after the start with $($arguments.Count) arguments"
    }
  }
  if ($engine -ne 'ready') { Skip 'the film plays at its place with its tracks' $engine }
}

Scenario 'save-video' {
  New-Profile
  Start-Player
  foreach ($from in 'Home', 'History') {
    Step "Save Video asks where to, from $from" {
      if ($from -eq 'Home') { Open-ByRightClick (Find 'A walk by the sea*' 'Button') }
      else { Press (Find 'History' 'Button'); $more = Find 'More, A walk by the sea' 'Button'; $more.SetFocus(); Press $more }
      Press (Find 'Save Video…' 'MenuItem')
      $dialog = Wait-For 'the dialog of Windows' {
        [Desk]::WindowsOf($Player.Id) | Where-Object { [Desk]::ClassOf($_) -eq '#32770' } | Select-Object -First 1
      } 20
      Start-Sleep -Seconds 1
      Save-Picture "Save Video from $from" -Screen
      Assert ([Desk]::TitleOf($dialog) -eq 'Save Video') "The title is '$([Desk]::TitleOf($dialog))'."
      $suggested = (Find-Id '1001' $dialog).Current.Name
      Assert ($suggested -eq 'A walk by the sea') "The suggested name is '$suggested'."
      [Desk]::PostMessage($dialog, 0x10, 0, 0) | Out-Null
      Wait-For 'the dialog to close' { $dialog -notin [Desk]::WindowsOf($Player.Id) } 10 | Out-Null
      Assert (-not (Test-Shown 'Cancel saving the video' 'Button')) 'A save runs after Cancel.'
    }
  }
}

Scenario 'shortcuts' {
  # The viewer's own keys: they must come back.
  New-Profile -Keybindings "open-file=F7`nmute=F8"
  $file = Join-Path $Profiles 'settings.json'
  $before = Get-Content $file -Raw
  $held = [IO.File]::Open($file, 'Open', 'Read', 'None')
  $warning = "Your settings file is in use, so your shortcuts can't be shown or changed right now. They are kept."
  try {
    Start-Player
    Step 'the player says that the settings cannot be read' {
      Save-Picture 'start while the settings are in use'
      Find "Your settings can't be read right now*" 'Text' -Seconds 3 | Out-Null
    }
    Press (Find 'Settings' 'Button')
    $settings = Wait-Window 'Settings*'
    Step 'Shortcuts warns and lets nothing be changed' {
      Select-Page 'Shortcuts' $settings
      Find $warning 'Text' $settings | Out-Null
      Save-Picture 'Shortcuts while the settings are in use' $settings
      Save-Tree 'Shortcuts while the settings are in use'
      Assert (-not (Test-Shown 'F7' 'Button' $settings)) 'It shows keys it cannot know.'
      $on = @(Find-All '' 'Button' $settings | Where-Object { $_.Current.IsEnabled -and $_.Current.Name -match '^(O|M|Space|Add|Reset|Reset all)$' })
      Assert (-not $on) "These buttons can be pressed: $(($on | ForEach-Object { $_.Current.Name }) -join ', ')."
    }
    Step 'Try again changes nothing while the file is still in use' {
      Press (Find 'Try again' 'Button' $settings)
      Start-Sleep -Seconds 1
      Find $warning 'Text' $settings | Out-Null
    }
  } finally { $held.Dispose() }
  Step 'Try again brings the keys of the viewer back' {
    Assert ((Get-Content $file -Raw) -eq $before) 'The file was changed while it was in use.'
    Press (Find 'Try again' 'Button' $settings)
    Wait-For 'the warning to go' { -not (Test-Shown $warning 'Text' $settings) } 5 | Out-Null
    Save-Picture 'Shortcuts after Try again' $settings
    Save-Tree 'Shortcuts after Try again'
    foreach ($key in 'F7', 'F8') { Find $key '' $settings | Out-Null }
    $kept = (Get-Content $file -Raw | ConvertFrom-Json).advanced.keybindings
    Assert ($kept -match 'open-file=F7' -and $kept -match 'mute=F8') "The file has '$kept'."
  }
}

foreach ($theme in 'Light', 'Dark') {
  Scenario "windows-$($theme.ToLowerInvariant())" {
    New-Profile -Theme $theme
    Start-Player
    $engine = Get-Engine
    Step 'Home' { Save-Picture 'Home'; Find "Resume, $($Films[0])" 'Button' | Out-Null }
    $expect = @{
      YouTube = { param($w) Find 'Filter this list, Enter searches YouTube' '' $w }
      Jellyfin = { param($w) Find 'Sign in to Jellyfin' 'Text' $w }
      Music = { param($w) Find 'Evening Tide' 'Text' $w -Seconds 30 }
    }
    foreach ($name in 'YouTube', 'Jellyfin', 'Music') {
      Step "the window $name" {
        Press (Find $name 'Button' $MainWindow)
        $window = Wait-Window $name
        & $expect[$name] $window | Out-Null
        Start-Sleep -Seconds 1
        Save-Picture $name $window
        Save-Tree $name
        Write-Nameless $name $window
        if ($name -eq 'Music') {
          (Find-All 'Evening Tide*' 'ListItem' $window | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
          Find 'Play First Light' 'Button' $window | Out-Null
          Save-Picture 'Music, an album' $window
          foreach ($view in 'Artists', 'Folders') {
            (Find $view 'ListItem' $window).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
            Save-Picture "Music, $view" $window
          }
        }
        Set-Size $window 760 700
        Save-Picture "$name 760x700" $window
        Close-Window $window
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      }
    }
    Step 'Settings, every page' {
      Press (Find 'Settings' 'Button' $MainWindow)
      $window = Wait-Window 'Settings*'
      Write-Nameless 'Settings' $window
      foreach ($page in 'Appearance', 'Playback', 'Subtitles', 'Video', 'Audio', 'Shortcuts', 'Integration', 'Advanced', 'About') {
        Select-Page $page $window
        Save-Picture "Settings, $page" $window
      }
      Close-Window $window
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    }
    Step 'Send Feedback' {
      Open-ByRightClick (Find 'Pick up where you left off*' 'Text' $MainWindow)
      Save-Picture 'the menu of the player'
      Press (Find 'Send Feedback…' 'MenuItem')
      Find 'Description' 'Edit' | Out-Null
      Save-Picture 'Send Feedback'
      Save-Tree 'Send Feedback'
      Set-Size $MainWindow 760 700
      Save-Picture 'Send Feedback 760x700'
      # The dialog has the lowest one.
      Press (Find-All 'Close' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
      Wait-Gone 'Description' 'Edit'
    }
    if ($engine -ne 'ready') { Skip 'Send to Scribe' "It needs a file that plays. $engine" }
  }
}

Scenario 'music-menu' {
  New-Profile
  Start-Player
  Press (Find 'Music' 'Button')
  $music = Wait-Window 'Music'
  $menu = 'Play Next', 'Add to Queue'
  $album = { Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30 }
  Step 'an album shows its songs' {
    (& $album).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
    foreach ($title in 'First Light', 'Slow Water', 'Evening Tide') { Find "Play $title" 'Button' $music | Out-Null }
  }
  foreach ($row in 'album', 'song') {
    $find = $row -eq 'album' ? $album : { Find 'Slow Water*' 'ListItem' $music }
    foreach ($way in 'right-click', 'Menu', 'Shift+F10') {
      Step "$way on the $row" {
        $element = & $find
        if ($way -eq 'right-click') { Open-ByRightClick $element } else { $element.SetFocus(); Send-Key $way }
        Assert-Menu $menu
        Save-Picture "$row by $way" $music
        Close-Menu
      }
    }
    foreach ($item in $menu) {
      Step "$item of the $row, while no music plays" {
        (& $find).SetFocus()
        Send-Key 'Menu'
        Press (Find $item 'MenuItem')
        Find 'No music is playing. Play something from here first, then add to its queue.' 'Text' $music | Out-Null
        Save-Picture "$item of the $row" $music
      }
    }
  }
}

# What the viewer sees on a machine where the engine cannot start.
Scenario 'no-engine' {
  New-Profile
  Start-Player
  $engine = Get-Engine
  if ($engine -eq 'ready') { Skip 'a player without its engine' 'The engine has started here.'; return }
  Write-Line "  $engine"
  $notice = "This machine's graphics driver*"
  $close = { # not the button of the window, which is above it
    if (-not (Test-Shown $notice 'Text')) { return }
    Press (Find-All 'Close' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
    Wait-Gone $notice 'Text'
  }
  Step 'Home says why nothing plays' { Find $notice 'Text' | Out-Null; Save-Picture 'the notice' }
  Step 'the notice can be closed, and playing from Home brings it back' {
    & $close
    Press (Find "Resume, $($Films[0])" 'Button')
    Find $notice 'Text' -Seconds 5 | Out-Null
    Save-Picture 'Resume on Home'
    Find "Resume, $($Films[0])" 'Button' | Out-Null
  }
  Step 'playing from History says it too' {
    & $close
    Press (Find 'History' 'Button')
    $more = Find "More, $($Films[2])" 'Button'
    $more.SetFocus(); Press $more
    Press (Find 'Play from start' 'MenuItem')
    Find $notice 'Text' -Seconds 5 | Out-Null
    Save-Picture 'Play from History'
  }
  Step 'a song of the Music window says it where the viewer looks' {
    Press (Find 'Music' 'Button' $MainWindow)
    $music = Wait-Window 'Music'
    $album = Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30
    $album.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
    Press (Find 'Play First Light' 'Button' $music)
    Start-Sleep -Seconds 1
    Save-Picture 'Play in Music' -Screen
    $said = Find-All '' 'Text' $music | Where-Object { $_.Current.Name -match 'play|engine' -and $_.Current.Name -notmatch '^Play' }
    Close-Window $music
    Assert $said 'The Music window says nothing.'
  }
  Step 'a film opened from Explorer says it too' {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    if (Test-Shown $notice 'Text') { & $close }
    $second = Start-Process $App -ArgumentList "`"$(Get-FilmPath $Films[4])`"" -PassThru
    Assert $second.WaitForExit(15000) 'The second start did not end.'
    Start-Sleep -Seconds 2
    Save-Picture 'a film from Explorer'
    Find $notice 'Text' -Seconds 3 | Out-Null
  }
  Stop-Player
  Step 'the player started by a film says it as well' {
    Start-Player @((Get-FilmPath $Films[4]))
    Save-Picture 'started by a film'
    Find $notice 'Text' | Out-Null
    Set-Size $MainWindow 760 700
    Save-Picture 'started by a film 760x700'
  }
}

function Open-Other([string]$Name) {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Press (Find $Name 'Button' $MainWindow)
  Wait-Window $Name
}

# What is drawn in the accent, one by one. The colours it found are given back.
function Test-Accents([string]$How) {
  $script:Found = [ordered]@{}
  $see = {
    param([string]$What, [System.Windows.Rect]$Box, [int]$AtLeast)
    $look = Get-Look $Box
    $script:Found[$What] = $look.Strongest
    Write-Line "  $How, ${What}: $($look.Coloured) coloured pixels, $($look.Strongest)"
    Assert ($look.Coloured -ge $AtLeast) "$What cannot be seen: $($look.Coloured) coloured pixels."
  }
  Step "${How}: +N more on Home" {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Start-Sleep -Milliseconds 400
    Save-Picture "$How, Home"
    & $see '+N more' (Find '+* more' 'Button').Current.BoundingRectangle 30
  }
  Step "${How}: the box of Stay signed in" {
    $window = Open-Other 'Jellyfin'
    Save-Picture "$How, Jellyfin" $window
    & $see 'Stay signed in' (Get-Part (Find-Id 'RememberBox' $window) 22) 80
    Close-Window $window
  }
  Step "${How}: the chosen feed of YouTube" {
    $window = Open-Other 'YouTube'
    Save-Picture "$How, YouTube" $window
    & $see 'the chosen feed' (Get-Part (Find-All 'For Me' 'ListItem' $window | Select-Object -First 1) 10) 20
    & $see 'the menu button' (Find-Id 'SideButton' $window).Current.BoundingRectangle 300
    Close-Window $window
  }
  Step "${How}: the page, a switch and a field of Settings" {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Press (Find 'Settings' 'Button' $MainWindow)
    $window = Wait-Window 'Settings*'
    Select-Page 'Playback' $window
    Save-Picture "$How, Settings Playback" $window
    & $see 'the chosen page' (Get-Part ([System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent((Find 'Playback' 'Text' $window))) 10) 20
    & $see 'a switch' (Get-Part (Find-Id 'ResumeToggle' $window) 48) 150
    Select-Page 'Video' $window
    Save-Picture "$How, Settings Video" $window
    & $see 'a slider' (Find-Id 'BrightnessSlider' $window).Current.BoundingRectangle 100
    Select-Page 'Integration' $window
    & $see 'Select all' (Find 'Select all' 'Hyperlink' $window).Current.BoundingRectangle 20
    Select-Page 'Shortcuts' $window
    $search = Find-Id 'ShortcutSearch' $window
    $search.SetFocus()
    Start-Sleep -Milliseconds 400
    Save-Picture "$How, Settings Shortcuts" $window
    & $see 'the field with the focus' $search.Current.BoundingRectangle 40
    Close-Window $window
  }
}

$Segments = [ordered]@{
  Appearance = 'ThemeLightBtn', 'ThemeDarkBtn', 'ThemeAutoBtn'
  Playback = 'Speed075', 'Speed100', 'Speed125', 'Speed150', 'Speed200', 'Skip5', 'Skip10', 'Skip30'
  Subtitles = 'SubSmall', 'SubNormal', 'SubLarge', 'SubBottom', 'SubRaised', 'SubStyleDefault', 'SubStyleBold', 'SubStyleClassic', 'SubStyleContrast'
  Video = 'Hwdec1', 'Hwdec0'
  Audio = 'Vol50', 'Vol75', 'Vol100'
}

function Test-Segments([string]$Where, [IntPtr]$Window) {
  foreach ($page in $Segments.Keys) {
    Step "${Where}: the labels of $page can be read" {
      Select-Page $page $Window
      [Desk]::SetCursorPos(5, 1000) | Out-Null
      Start-Sleep -Milliseconds 400
      Save-Picture "$Where, $page" $Window
      $weak = foreach ($id in $Segments[$page]) {
        $button = Find-Id $id $Window
        $look = Get-Contrast $button
        $text = '{0} {1:n1} ({2} on {3})' -f $button.Current.Name, $look.Ratio, $look.Text.Name.Substring(2), $look.Ground.Name.Substring(2)
        Write-Line "  $Where, ${page}: $text"
        if ($look.Ratio -lt 4.5) { $text }
      }
      Assert (-not $weak) "Below 4.5: $($weak -join '; ')."
    }
  }
  Step "${Where}: the actions and keys of Shortcuts can be read" {
    Select-Page 'Shortcuts' $Window
    Start-Sleep -Milliseconds 400
    Save-Picture "$Where, Shortcuts" $Window
    $weak = foreach ($name in 'Play / Pause', 'Space', 'Seek Back', 'Left') {
      $look = Get-Contrast (Find $name 'Text' $Window) 0
      $text = '{0} {1:n1} ({2} on {3})' -f $name, $look.Ratio, $look.Text.Name.Substring(2), $look.Ground.Name.Substring(2)
      Write-Line "  $Where, Shortcuts: $text"
      if ($look.Ratio -lt 4.5) { $text }
    }
    Assert (-not $weak) "Below 4.5: $($weak -join '; ')."
  }
}

# Settings in the theme of the player, when Windows has the other one.
Scenario 'settings-contrast' {
  $personal = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'
  foreach ($pair in @('Dark', 1, 'light'), @('Light', 0, 'dark')) {
    $theme, $light, $windows = $pair
    Set-ItemProperty $personal AppsUseLightTheme $light -Type DWord
    New-Profile -Theme $theme
    Start-Player
    Press (Find 'Settings' 'Button' $MainWindow)
    $window = Wait-Window 'Settings*'
    Test-Segments "$theme on $windows" $window
    Step "$theme on ${windows}: the note about hiding the controls is shown whole" {
      Select-Page 'Playback' $window
      $note = (Find 'Auto-hides the controls*' 'Text' $window).Current.BoundingRectangle
      Assert ($note.Height -gt 22) "It is one line, $($note.Height) high."
    }
    Stop-Player
  }
  Set-ItemProperty $personal AppsUseLightTheme 1 -Type DWord
}

Scenario 'high-contrast' {
  if (-not [Desk]::SetHighContrast($true)) { Skip 'Settings in high contrast' 'Windows did not switch it on.'; return }
  try {
    Start-Sleep -Seconds 4 # Windows changes its theme
    New-Profile
    Start-Player
    Press (Find 'Settings' 'Button' $MainWindow)
    $window = Wait-Window 'Settings*'
    $system = [Desk]::GetSysColor(5)
    Write-Line ('  the window colour of Windows: {0:X2}{1:X2}{2:X2}' -f ($system -band 255), ($system -shr 8 -band 255), ($system -shr 16 -band 255))
    Test-Segments 'high contrast' $window
  } finally {
    Stop-Player
    [Desk]::SetHighContrast($false) | Out-Null
  }
}

Scenario 'accents' {
  foreach ($theme in 'Light', 'Dark') {
    New-Profile -Theme $theme
    Start-Player
    Test-Accents $theme
    $own = $Found
    Step "${theme}: the accent of Windows takes effect at once" {
      Press (Find 'Settings' 'Button' $MainWindow)
      $window = Wait-Window 'Settings*'
      Select-Page 'Appearance' $window
      Press (Find-Id 'AccentSystemBtn' $window)
      Start-Sleep -Milliseconds 700
      Save-Picture "$theme, Appearance with the accent of Windows" $window
      Close-Window $window
    }
    Test-Accents "$theme, accent of Windows"
    Step "${theme}: every one of them has another colour now" {
      $same = @($own.Keys | Where-Object { $Found[$_] -eq $own[$_] })
      Assert (-not $same) "Still in the old colour: $($same -join ', ')."
    }
    Stop-Player
  }
}

# The sign-in form stands in the middle, whatever the width.
Scenario 'jellyfin-form' {
  New-Profile
  Start-Player
  $window = Open-Other 'Jellyfin'
  foreach ($width in 900, 760) {
    Step "the form is in the middle at a width of $width" {
      Set-Size $window $width 700
      Save-Picture "Jellyfin $width" $window
      $panel = (Find-Id 'SignInPanel' $window).Current.BoundingRectangle
      $field = (Find-Id 'ServerBox' $window).Current.BoundingRectangle
      $left = $field.X - $panel.X; $right = $panel.Right - $field.Right
      Write-Line "  the page is $($panel.Width) wide; the fields begin at $left and end $right before its right edge"
      Assert ([Math]::Abs($left - $right) -le 2) "The form is off the middle: $left on the left, $right on the right."
    }
  }
}

Scenario 'captions' {
  $personal = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'
  if (-not (Test-Path $personal)) { New-Item $personal | Out-Null }
  $others = 'YouTube', 'Jellyfin', 'Music', 'Settings'
  foreach ($pair in @('Dark', 1, 'light'), @('Light', 0, 'dark')) {
    $theme, $light, $windows = $pair
    Set-ItemProperty $personal AppsUseLightTheme $light -Type DWord
    New-Profile -Theme $theme
    Start-Player
    $open = @{}
    foreach ($name in $others) {
      Step "$theme player on a $windows Windows: $name" {
        $open[$name] = Open-Other $name
        Assert-Caption $name $open[$name]
        Save-Picture "$theme on $windows, $name" $open[$name]
      }
    }
    $other = $theme -eq 'Dark' ? 'Light' : 'Dark'
    Step "the theme changes to $other while they are open" {
      [Desk]::SetForegroundWindow($open['Settings']) | Out-Null
      Select-Page 'Appearance' $open['Settings']
      Press (Find $other 'Button' $open['Settings'])
      Start-Sleep -Milliseconds 700
    }
    foreach ($name in $others) {
      Step "$name after the change to $other on a $windows Windows" {
        Assert-Caption $name $open[$name]
        Save-Picture "$name changed to $other" $open[$name]
      }
    }
    Skip "$theme player on a $windows Windows: Send to Scribe" 'It needs a file that plays.'
    Stop-Player
  }
  Set-ItemProperty $personal AppsUseLightTheme 1 -Type DWord
}

Scenario 'lyrics' {
  New-Profile
  Start-Player
  $engine = Get-Engine
  if ($engine -ne 'ready') {
    Skip 'the lyrics of a song and Stage' $engine
    Skip 'a song parks the film, and the film comes back' $engine
  }
}

$counts = $Journal | Group-Object Result -NoElement | ForEach-Object { "$($_.Count) $($_.Name)" }
Write-Line "Steps: $($counts -join ', ')"
ConvertTo-Json @($Journal) | Set-Content (Join-Path $Out 'journal.json')
if ($env:GITHUB_STEP_SUMMARY) {
  $rows = $Journal | ForEach-Object { "| $($_.Scenario) | $($_.Step) | $($_.Result) | $($_.Why -replace '\|', '/') | $($_.Picture) |" }
  @('| Scenario | Step | Result | Why | Picture |', '|---|---|---|---|---|') + $rows | Add-Content $env:GITHUB_STEP_SUMMARY
}
if ($Journal | Where-Object Result -eq 'failed') { exit 1 }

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
  # Only these scenarios or groups (wildcards allowed).
  [string[]]$Only = @('*'),
  [switch]$ThrowAwayProfile,
  # Where Windows leaves a dump when the player crashes. scripts/windows-ui-check-crash.ps1 reads it.
  [string]$Dumps = (Join-Path $env:TEMP 'ui-check-dumps'),
  # Also open the sign-in page of Google. Nothing is typed into it.
  [switch]$GoogleSignIn,
  # What this run cannot check, and is not asked to: 'stand-in', 'google', 'engine'. A scenario that is skipped as a whole for
  # any other reason is red, because a green run says that it was checked.
  [string[]]$MaySkip = @()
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

    /// <summary>Moves the mouse as a hand does. A cursor that is only put somewhere is not over anything for the app.</summary>
    public static void Move(int x, int y)
    {
        SetCursorPos(x - 6, y);
        for (int i = 0; i < 6; i++)
        {
            var input = new Input { Type = 0 };
            input.U.Mouse = new MouseInput { X = 1, Flags = 1 };
            if (SendInput(1, new[] { input }, Marshal.SizeOf<Input>()) != 1) throw new InvalidOperationException("The mouse was not moved.");
            System.Threading.Thread.Sleep(30);
        }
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
    if ($Player -and $Player.HasExited) { Save-Crash | Out-Null; throw "The player has ended by itself (0x$('{0:X8}' -f $Player.ExitCode)) while waiting for $What" }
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

$Before = $null # what waited at first
$Kept = $null # what waited, from one step to the next
$Told = 0 # the process whose end was seen to
$DumpKey = "HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\$(Split-Path $App -Leaf)"
New-Item -ItemType Directory -Force $Dumps | Out-Null
New-Item $DumpKey -Force | Out-Null
# With OKP_UI_CHECK_DEBUGGER=1 a debugger on every player writes the dump: Windows itself wrote one for a crash in four at best.
if ($env:OKP_UI_CHECK_DEBUGGER) { Remove-Item $DumpKey -Recurse -Force; New-Item 'HKCU:\ui-check' -Force | Out-Null; $DumpKey = 'HKCU:\ui-check' }
Set-ItemProperty $DumpKey DumpFolder $Dumps -Type ExpandString
Set-ItemProperty $DumpKey DumpType 2 -Type DWord

# The player ended and nobody had asked it to, or it failed while it closed. True when that was a crash.
function Save-Crash {
  if (-not $Player -or -not $Player.HasExited -or $Told -eq $Player.Id) { return $false }
  $script:Told = $Player.Id
  if ($Player.ExitCode -eq 0) { return $false }
  $dump = Join-Path $Dumps "$(Split-Path $App -Leaf).$($Player.Id).dmp"
  $size = -1
  foreach ($look in 1..25) { # it is large, and written after the end
    $file = Get-Item $dump -ErrorAction Ignore
    if ($file -and $file.Length -gt 0 -and $file.Length -eq $size) { break }
    $size = $file ? $file.Length : -1
    Start-Sleep -Seconds 1
  }
  if (-not $file) { Write-Line "NOTE the service that makes dumps is $((Get-Service WerSvc -ErrorAction Ignore).Status)" }
  Write-Line ('CRASH the player {0} ended with 0x{1:X8}; {2}' -f $Player.Id, $Player.ExitCode, ($file ? "a dump of $([int]($size / 1MB)) MB" : 'there is no dump'))
  Get-WinEvent -FilterHashtable @{ LogName = 'Application'; StartTime = $Player.StartTime } -ErrorAction Ignore |
    Where-Object { $_.Message -match [regex]::Escape((Split-Path $App -Leaf)) } |
    ForEach-Object { "$($_.TimeCreated) $($_.ProviderName)`n$($_.Message)`n" } | Set-Content (Join-Path $Out "crash-$($Player.Id)-events.txt")
  $true
}

# The logs of every player, also of those whose profile goes.
function Save-Logs {
  $log = Get-ChildItem (Join-Path $LocalData 'logs') -File -ErrorAction Ignore
  if (-not $log -or -not $Scenario) { return }
  $log | Move-Item -Destination (New-Item -ItemType Directory -Force (Join-Path $Out "logs/$Scenario")) -Force -ErrorAction Ignore
}

function Start-Player([string[]]$Arguments = @(), [string]$Folder = $Media) {
  $start = [Diagnostics.ProcessStartInfo]::new($App)
  foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
  $start.WorkingDirectory = $Folder
  $start.UseShellExecute = $false
  Start-Service WerSvc -ErrorAction Ignore # it stops when idle, and two of four crashes came before it was back
  $script:Player = [Diagnostics.Process]::Start($start)
  if ($env:OKP_UI_CHECK_DEBUGGER) {
    # Second chances alone: the first ones are the app's own business.
    $orders = Join-Path $env:TEMP "cdb-$($Player.Id).txt"
    "sxd *`nsxd av`nsxn ld`n.childdbg 0`ng`n.lastevent`n.exr -1`n.dump /ma /o `"$(Join-Path $Dumps "$(Split-Path $App -Leaf).$($Player.Id).dmp")`"`ngn`nq" | Set-Content $orders -Encoding ascii
    Start-Process "${env:ProgramFiles(x86)}\Windows Kits\10\Debuggers\x64\cdb.exe" -WindowStyle Hidden -ArgumentList "-G -p $($Player.Id) -logo `"$(Join-Path $Out "cdb-$($Player.Id).txt")`" -cf `"$orders`""
  }
  $script:MainWindow = Wait-For 'the window of the player' {
    if ($Player.HasExited) { Save-Crash | Out-Null; throw "The player ended with code $($Player.ExitCode)." }
    Get-AppWindows | Select-Object -First 1
  } 60
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Start-Sleep -Seconds 2
}

function Stop-Player {
  $crashed = Save-Crash
  if ($Player -and -not $Player.HasExited) {
    foreach ($window in Get-AppWindows) { [Desk]::PostMessage($window, 0x10, 0, 0) | Out-Null }
    if ($Player.WaitForExit(8000)) { $crashed = Save-Crash } else { Write-Line 'NOTE the player did not end within 8 s of closing its windows' }
  }
  if ($crashed) { # else a step that waited for something has said it
    $Journal.Add([pscustomobject]@{ Scenario = $Scenario; Step = '(the player)'; Result = 'failed'; Why = 'It crashed.'; Picture = '' })
    Write-Line "FAIL $Scenario | (the player): it crashed."
  }
  if ($Player) { $script:Told = $Player.Id }
  Get-Process OkPlayer -ErrorAction Ignore | Stop-Process -Force
  Start-Sleep -Milliseconds 500
}

# A focused regression can also run with the wider scenario selected by the Windows job.
function Scenario([string]$Name, [scriptblock]$Do, [string]$Group = '') {
  if (-not ($Only | Where-Object { $Name -like $_ -or ($Group -and $Group -like $_) })) { return }
  $script:Scenario = $Name
  Write-Line "---- $Name"
  try { & $Do } catch {
    $Journal.Add([pscustomobject]@{ Scenario = $Name; Step = '(the scenario itself)'; Result = 'failed'; Why = $_.Exception.Message; Picture = '' })
    Write-Line "FAIL $Name | (the scenario itself): $($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))"
    try { Save-Picture 'FAILED scenario' -Screen } catch { }
  } finally {
    Stop-Player
    Save-Logs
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

$Codes = @{ Tab = 9; Enter = 13; Esc = 27; Menu = 0x5D; F10 = 0x79; Left = 0x25; Right = 0x27; Space = 0x20; Shift = 0x10; Ctrl = 0x11; Down = 0x28; Up = 0x26; Home = 0x24; End = 0x23; F2 = 0x71; F5 = 0x74; Del = 0x2E; Back = 8; PageDown = 0x22; PageUp = 0x21 }
$Extended = 0x5D, 0x22, 0x21, 0x28, 0x26, 0x25, 0x27, 0x24, 0x23, 0x2E
function Send-Key([string]$Chord) {
  $keys = @($Chord -split '\+' | ForEach-Object { $Codes.ContainsKey($_) ? $Codes[$_] : [int][char]$_.ToUpperInvariant() })
  foreach ($key in $keys) { [Desk]::Key($key, $false, $key -in $Extended) }
  [array]::Reverse($keys)
  foreach ($key in $keys) { [Desk]::Key($key, $true, $key -in $Extended) }
  Start-Sleep -Milliseconds 200
}

# Small letters, digits and spaces, as a viewer types them.
function Send-Text([string]$Text) {
  foreach ($letter in $Text.ToUpperInvariant().ToCharArray()) { [Desk]::Key([int]$letter, $false, $false); [Desk]::Key([int]$letter, $true, $false); Start-Sleep -Milliseconds 25 }
  Start-Sleep -Milliseconds 500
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

$ListUrl = 'https://www.youtube.com/playlist?list=PLokplayertst0001'
$LongName = 'Everything we wanted to watch together before the summer ends, in the order we agreed on'

# Files with one that is gone, sources that are mixed, a YouTube page, a long name, and titles of a Jellyfin account that
# is not signed in.
function New-Playlists {
  $file = { param($Name) @{ label = $Name; source = @{ kind = 'local'; path = (Get-FilmPath $Name) } } }
  $video = @{ label = 'A walk by the sea'; source = @{ kind = 'youtube'; url = $OnlineUrl } }
  $title = @{ label = 'A title of somebody else'; source = @{ kind = 'jellyfin'; profile = 'ab' * 32; item = [guid]::NewGuid().ToString(); edition = '0123456789abcdef0123456789abcdef' } }
  $copy = { param($Name, $Entries) @{ id = [guid]::NewGuid().ToString(); label = $Name; content = @{ kind = 'snapshot'; entries = @($Entries) } } }
  $saved = @(
    & $copy 'Friday films' @((& $file $Films[4]), (& $file 'Moved Away'), (& $file $Films[5]))
    & $copy 'Mixed evening' @((& $file $Films[6]), $video)
    & $copy $LongName @($Films | ForEach-Object { & $file $_ })
    @{ id = [guid]::NewGuid().ToString(); label = 'From the author'; content = @{ kind = 'original'; url = $ListUrl } }
    & $copy 'Hidden from others' @($title)
  )
  @{ version = 1; playlists = $saved } | ConvertTo-Json -Depth 8 | Set-Content (Join-Path $Profiles 'playlists.json')
}

function Read-Playlists { @((Get-Content (Join-Path $Profiles 'playlists.json') -Raw | ConvertFrom-Json).playlists | ForEach-Object { $_.label }) }

# The newest is the first film; then the online video; then the other films. Its last entry is a file that is gone.
function New-Profile([string]$Theme = 'Light', [switch]$NoHistory, [string]$Keybindings = '', [switch]$Playlists, [hashtable]$Look = @{}, [string[]]$Folders = @()) {
  Stop-Player
  Save-Logs
  foreach ($folder in $Profiles, $LocalData) { if (Test-Path $folder) { Remove-Item $folder -Recurse -Force } }
  $posters = New-Item -ItemType Directory -Force (Join-Path $Profiles 'posters')
  $settings = [ordered]@{ version = 2; appearance = @{ theme = $Theme }; updates = @{ auto_check = $false } }
  foreach ($key in $Look.Keys) { $settings.appearance[$key] = $Look[$key] }
  if ($Keybindings) { $settings.advanced = @{ keybindings = $Keybindings } }
  $settings | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'settings.json')
  @{ folders = @(Join-Path $Media 'Music') } | ConvertTo-Json | Set-Content (Join-Path $Profiles 'music-folders.json')
  if ($Playlists) { New-Playlists }
  if ($Folders) {
    @{ version = 1; folders = @($Folders | ForEach-Object { @{ path = $_; online = $false } }) } | ConvertTo-Json -Depth 4 |
      Set-Content (Join-Path $Profiles 'library-folders.json')
  }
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

# --- the Playlists window ----------------------------------------------------------------------------------------
function Open-Playlists {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Open-ByRightClick (Find 'Pick up where you left off*' 'Text' $MainWindow)
  Press (Find 'Playlists…' 'MenuItem')
  Wait-Window 'Playlists'
}

function Select-Playlist([string]$Name, [IntPtr]$Window) {
  (Find "$Name, *" 'ListItem' $Window).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
  Wait-For "the tracks of '$Name'" { Find-All 'Playlist options' 'Button' $Window | Select-Object -First 1 } 5 | Out-Null
  Start-Sleep -Milliseconds 500
}

function Get-Rows([string]$List, [IntPtr]$Window) {
  $condition = [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::ListItem)
  @((Find-Id $List $Window).FindAll($Descendants, $condition) | ForEach-Object { $_.Current.Name })
}

# --- the Library window ------------------------------------------------------------------------------------------
$Mine = Join-Path $Media 'My videos'
$Nothing = Join-Path $Media 'Empty folder'
$Many = Join-Path $Media 'Two thousand'
$Gone = Join-Path $Media 'Gone folder'

# Films with numbers, folders in folders, and links that lead nowhere.
function New-Library {
  if (Test-Path $Mine) { return }
  $film = Get-FilmPath $Films[0]
  foreach ($folder in "$Mine\Trips\Deep", $Nothing, $Many) { New-Item -ItemType Directory -Force $folder | Out-Null }
  foreach ($name in 'Clip 2.mkv', 'Clip 10.mkv', 'Trips\Harbor.mkv', 'Trips\Deep\Inner.mkv') { New-Item -ItemType HardLink (Join-Path $Mine $name) -Target $film | Out-Null }
  Set-Content (Join-Path $Mine 'notes.txt') 'not a video'
  $target = New-Item -ItemType Directory (Join-Path $Media 'soon gone')
  New-Item -ItemType Junction (Join-Path $Mine 'Dead junction') -Target $target | Out-Null
  $link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $Mine 'Dead shortcut.lnk'))
  $link.TargetPath = Join-Path $target 'film.mkv'
  $link.Save()
  Remove-Item $target -Recurse -Force
  1..2000 | ForEach-Object { [IO.File]::Create((Join-Path $Many "Video $_.mkv")).Dispose() }
}

function Open-Library {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Open-ByRightClick (Find 'Pick up where you left off*' 'Text' $MainWindow)
  Press (Find 'Library…' 'MenuItem')
  Wait-Window 'Library'
}

function Switch-Private([switch]$Playing) {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Open-ByRightClick ($Playing ? $UIA::FromHandle($MainWindow) : (Find 'Pick up where you left off*' 'Text' $MainWindow))
  (Wait-For 'Private session' { Find-All 'Private session' '' | Select-Object -First 1 }).GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle()
  Start-Sleep -Seconds 1
}

function Read-Folders { @((Get-Content (Join-Path $Profiles 'library-folders.json') -Raw | ConvertFrom-Json).folders | ForEach-Object { $_.path }) }

# --- servers on this computer --------------------------------------------------------------------------------------
Add-Type -TypeDefinition @'
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;

/// <summary>A small web server on 127.0.0.1. The first rule whose pattern fits "METHOD target|authorization" answers.</summary>
public sealed class FakeServer : IDisposable
{
    public sealed class Rule { public string Pattern, Inside; public int Status; public string Type; public byte[] Body; }
    readonly TcpListener _listener = new TcpListener(IPAddress.Loopback, 0);
    public readonly List<Rule> Rules = new List<Rule>();
    public readonly ConcurrentQueue<string> Calls = new ConcurrentQueue<string>();
    /// <summary>Connections are taken, and nothing is ever said.</summary>
    public volatile bool Silent;
    /// <summary>A request is read, and its answer waits until this is false.</summary>
    public volatile bool Hold;
    public volatile int HoldAfterBytes;
    public volatile bool WaitingForBytes;
    /// <summary>The same for the requests that fit this pattern alone.</summary>
    public volatile string HoldFor;
    public int Port { get { return ((IPEndPoint)_listener.LocalEndpoint).Port; } }

    public FakeServer()
    {
        _listener.Start();
        new Thread(() =>
        {
            try { while (true) { var client = _listener.AcceptTcpClient(); new Thread(() => Serve(client)) { IsBackground = true }.Start(); } }
            catch (SocketException) { } catch (ObjectDisposedException) { }
        }) { IsBackground = true }.Start();
    }

    public void Json(string pattern, string body, int status = 200) { Bytes(pattern, "application/json", Encoding.UTF8.GetBytes(body), status); }
    public void Bytes(string pattern, string type, byte[] body, int status = 200)
    {
        lock (Rules) Rules.Add(new Rule { Pattern = pattern, Status = status, Type = type, Body = body });
    }

    /// <summary>For addresses that differ only in what is sent to them.</summary>
    public void Inside(string pattern, string inside, string body, int status = 200)
    {
        lock (Rules) Rules.Add(new Rule { Pattern = pattern, Inside = inside, Status = status, Type = "application/json", Body = Encoding.UTF8.GetBytes(body) });
    }
    /// <summary>From now on this is refused, whatever was said of it before.</summary>
    public void Refuse(string pattern, int status = 403)
    {
        lock (Rules) Rules.Insert(0, new Rule { Pattern = pattern, Status = status, Type = "application/json", Body = Encoding.UTF8.GetBytes("{}") });
    }
    /// <summary>The last <see cref="Refuse"/> is over.</summary>
    public void Allow() { lock (Rules) Rules.RemoveAt(0); }
    public void Forget() { lock (Rules) Rules.Clear(); }

    void Serve(TcpClient client)
    {
        try
        {
            using (client)
            {
                var stream = client.GetStream();
                if (Silent) { Calls.Enqueue("(a connection, no answer)"); while (Silent) Thread.Sleep(100); return; }
                var head = new StringBuilder();
                while (!head.ToString().EndsWith("\r\n\r\n")) { int b = stream.ReadByte(); if (b < 0) return; head.Append((char)b); }
                var length = Regex.Match(head.ToString(), @"(?im)^content-length:\s*(\d+)");
                var sent = new StringBuilder();
                for (int left = length.Success ? int.Parse(length.Groups[1].Value) : 0; left > 0; left--) { int b = stream.ReadByte(); if (b < 0) return; sent.Append((char)b); }
                var line = head.ToString().Split('\r')[0].Split(' ');
                string call = line[0] + " " + line[1];
                Calls.Enqueue(call);
                string asked = call + "|" + Regex.Match(head.ToString(), @"(?im)^authorization:\s*(.*?)\r").Groups[1].Value;
                Rule rule;
                lock (Rules) rule = Rules.Find(r => Regex.IsMatch(asked, r.Pattern) && (r.Inside == null || Regex.IsMatch(sent.ToString(), r.Inside))) ?? new Rule { Status = 404, Type = "application/json", Body = Encoding.UTF8.GetBytes("{\"detail\":\"Not Found\"}") };
                while (Silent || Hold || (HoldFor != null && Regex.IsMatch(call, HoldFor))) Thread.Sleep(100);
                var part = Regex.Match(head.ToString(), @"(?im)^range:\s*bytes=(\d+)-(\d*)\s*\r"); // a player that seeks
                int from = Regex.IsMatch(rule.Type, "^(video|audio)/") && part.Success ? Math.Min(int.Parse(part.Groups[1].Value), rule.Body.Length) : 0;
                int past = Regex.IsMatch(rule.Type, "^(video|audio)/") && part.Success && part.Groups[2].Value != "" ? (int)Math.Min(long.Parse(part.Groups[2].Value) + 1, rule.Body.Length) : rule.Body.Length;
                string range = part.Success && Regex.IsMatch(rule.Type, "^(video|audio)/") ? "Accept-Ranges: bytes\r\nContent-Range: bytes " + from + "-" + (past - 1) + "/" + rule.Body.Length + "\r\n" : "";
                var answer = Encoding.ASCII.GetBytes("HTTP/1.1 " + (range == "" ? rule.Status : 206) + " X\r\nContent-Type: " + rule.Type + "\r\n" + range + "Content-Length: " + (past - from) + "\r\nConnection: close\r\n\r\n");
                stream.Write(answer, 0, answer.Length);
                int limit = HoldAfterBytes;
                if (limit > 0 && past > limit)
                {
                    int sentTo = Math.Max(from, limit);
                    stream.Write(rule.Body, from, sentTo - from);
                    from = sentTo;
                    WaitingForBytes = true;
                    while (HoldAfterBytes > 0) Thread.Sleep(100);
                }
                stream.Write(rule.Body, from, past - from);
            }
        }
        catch (IOException) { } catch (SocketException) { }
    }

    public void Dispose() { Silent = Hold = false; HoldAfterBytes = 0; HoldFor = null; _listener.Stop(); }
}
'@

function Get-Item32([int]$Number) { '{0:d32}' -f $Number }

# What the button of the controls at the bottom offers: the sound tracks, or the subtitles, with a mark on the one that plays.
# The two buttons have no names; they are the last ones before the button of the chapters.
function Open-Switcher([ValidateSet('Audio', 'Subtitles')][string]$Kind) {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  $frame = [Desk]::FrameOf($MainWindow)
  foreach ($y in 200, 220) { [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + $y)) }
  $chapters = (Wait-For 'the controls' { Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ChaptersButton' -and -not $_.Current.BoundingRectangle.IsEmpty } | Select-Object -First 1 }).Current.BoundingRectangle
  $row = @(Find-All '' 'Button' $MainWindow | Where-Object { $box = $_.Current.BoundingRectangle; -not $box.IsEmpty -and [Math]::Abs($box.Y - $chapters.Y) -lt 10 -and $box.X -lt $chapters.X } |
      Sort-Object { $_.Current.BoundingRectangle.X })
  Press $row[$Kind -eq 'Audio' ? -1 : -2]
  Find ($Kind -eq 'Audio' ? 'OUTPUT DEVICE' : 'Add subtitle file*') '' | Out-Null
  Start-Sleep -Milliseconds 500
}
function Get-SecondSubtitles([string]$Choose) { # the list below the first one
  Open-Switcher 'Subtitles'
  $tracks = @(Find-All '' 'Button' | Where-Object { $_.Current.Name -match "^($([char]0x2713)\s+)?(eng|fra|und|Track \d+)\b|EXT$| · Jellyfin|^Off$" })
  $at = [array]::LastIndexOf(@($tracks | ForEach-Object { $_.Current.Name }), 'Off')
  Assert ($at -gt 0) 'There is no list of the second subtitles.'
  $tracks = @($tracks | Select-Object -Skip ($at + 1))
  if ($Choose) { Press ($tracks | Where-Object { $_.Current.Name -like "*$Choose*" } | Select-Object -First 1); Start-Sleep -Seconds 1; return }
  Send-Key 'Esc'; Start-Sleep -Milliseconds 500
  @($tracks | ForEach-Object { $_.Current.Name }) -join ' / '
}
function Get-SubtitleDelay([string]$Set) { # in ms, as the field says it
  Open-Switcher 'Subtitles'
  $field = Wait-For 'the field for the delay' { Find-All '' 'Edit' | Where-Object { $_.Current.AutomationId -eq 'SubDelayBox' } | Select-Object -First 1 } 5
  $value = $field.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
  if ($Set) { $field.SetFocus(); Start-Sleep -Milliseconds 300; $value.SetValue($Set); Send-Key 'Enter'; Start-Sleep -Milliseconds 700 }
  $now = $value.Current.Value
  (Find 'Add subtitle file*' 'Button').SetFocus() # the field keeps every Esc for itself
  Start-Sleep -Milliseconds 300
  Send-Key 'Esc'; Start-Sleep -Milliseconds 700
  Assert (-not (Find-All 'Add subtitle file*' 'Button')) 'The subtitles are still open.'
  $now
}
function Set-Loop { # from here for some seconds; returns its end
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Send-Key 'L'; Start-Sleep -Seconds 3; Send-Key 'L'
  $said = Find 'A*B loop: *:* * *:*' 'Text' $MainWindow -Seconds 4
  Write-Line "  '$($said.Current.Name)'"
  Get-Seconds ([regex]::Matches($said.Current.Name, '\d+:\d\d')[1].Value)
}
function Test-Loop([int]$End) { # whether it still plays the same seconds over
  Start-Sleep -Seconds 9
  $time = Get-PlayingTime
  Write-Line "  the loop ends at $End s, nine seconds later it is at $time s"
  $time -le $End + 1
}
function Read-Messages([double]$Seconds) { # every one that is shown meanwhile
  $seen = [ordered]@{}; $watch = [Diagnostics.Stopwatch]::StartNew()
  while ($watch.Elapsed.TotalSeconds -lt $Seconds) { foreach ($text in Find-All '' 'Text' $MainWindow) { try { $seen[$text.Current.Name] = $true } catch { } } }
  @($seen.Keys | Where-Object { $_ -match 'loop|play this file|Subtitle delay' })
}

function Get-Tracks([ValidateSet('Audio', 'Subtitles')][string]$Kind, [string]$Choose) {
  Open-Switcher $Kind
  $mark = [char]0x2713
  $tracks = @(Find-All '' 'Button' | Where-Object { $_.Current.Name -match "^($mark\s+)?(eng|fra|und|Track \d+)\b|EXT$| · Jellyfin|^Off$" })
  if ($Kind -eq 'Subtitles') { # the list of the second subtitles has the same rows
    $tracks = @($tracks | Select-Object -Skip 1)
    $second = [array]::IndexOf(@($tracks | ForEach-Object { $_.Current.Name }), 'Off')
    if ($Choose -eq 'Off') { Press (Find 'Off' 'Button'); Start-Sleep -Seconds 1; return }
    if ($second -ge 0) { $tracks = @($tracks | Select-Object -First $second) }
  }
  $names = @($tracks | ForEach-Object { $_.Current.Name })
  if ($Choose) {
    $wanted = $tracks | Where-Object { $_.Current.Name -like "*$Choose*" } | Select-Object -First 1
    Assert $wanted "There is no '$Choose' among '$($names -join ' / ')'."
    Press $wanted; Start-Sleep -Seconds 1
    return
  }
  Send-Key 'Esc'; Start-Sleep -Milliseconds 500
  $names -join ' / '
}

function Add-SubtitleFile([string]$Path) { # through the window of Windows for files
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  $frame = [Desk]::FrameOf($MainWindow)
  Get-Tracks 'Subtitles' | Out-Null # the controls are there now
  $chapters = (Find-Id 'ChaptersButton' $MainWindow).Current.BoundingRectangle
  $row = @(Find-All '' 'Button' $MainWindow | Where-Object { $box = $_.Current.BoundingRectangle; -not $box.IsEmpty -and [Math]::Abs($box.Y - $chapters.Y) -lt 10 -and $box.X -lt $chapters.X } |
      Sort-Object { $_.Current.BoundingRectangle.X })
  Press $row[-2]
  Press (Find 'Add subtitle file*' 'Button')
  Set-Clipboard $Path
  Start-Sleep -Seconds 4 # it opens slowly the first time, with the focus in the field for the name
  Send-Key 'Ctrl+V'
  Start-Sleep -Milliseconds 500
  Send-Key 'Enter'
  Find "Subtitles added: $(Split-Path -Leaf $Path)" 'Text' $MainWindow | Out-Null
  Start-Sleep -Seconds 1
}

# A Jellyfin server with one library of films and two of music, one of them empty.
# -Playable: with a film first that can be played. -Refusing: with songs that can be played, a film marked for adults, and a
# library that the server lists and does not open.
function New-JellyfinServer([switch]$Playable, [switch]$Refusing, [switch]$Subtitles) {
  $server = [FakeServer]::new()
  $id = { param($n) Get-Item32 $n }
  $json = { param($value) ConvertTo-Json $value -Depth 8 -Compress }
  $page = { param($rows) & $json @{ Items = @($rows); TotalRecordCount = @($rows).Count } }
  $film = {
    param($n, $name, $minutes, $at, $more = @{})
    $row = @{ Id = (& $id $n); Name = $name; Type = 'Movie'; MediaType = 'Video'; ParentId = (& $id 1); ProductionYear = 2020 + $n % 6; RunTimeTicks = $minutes * 600000000L
      ImageTags = @{ Primary = "t$n" }; MediaSourceCount = 1; Container = 'mkv'
      UserData = @{ ItemId = (& $id $n); PlaybackPositionTicks = $at * 600000000L; PlayedPercentage = 100 * $at / $minutes; PlayCount = 1; Played = $false; LastPlayedDate = '2026-12-20T20:00:00Z' } }
    foreach ($key in $more.Keys) { $row[$key] = $more[$key] }
    $row
  }
  $films = @(
    & $film 101 'Northern Harbour' 104 41
    & $film 102 'The Astonishingly Long Voyage of the Good Ship Meridian' 131 12
    & $film 103 'Pilot' 48 30 @{ Type = 'Episode'; SeriesName = 'Tidewater'; ParentIndexNumber = 1; IndexNumber = 1 }
    & $film 104 'Lanterns' 92 60
    & $film 105 'Second Snow' 88 5
    & $film 106 'The Orchard Wall' 110 70
    & $film 107 'Cold Front' 97 20
    & $film 108 'Marram' 101 33
    & $film 109 'Slack Water' 99 44
  )
  if ($Playable) {
    $streams = @(@{ Type = 'Video'; Index = 0; Height = 720; Codec = 'h264' }, @{ Type = 'Audio'; Index = 1; Codec = 'aac'; IsExternal = $false })
    if ($Subtitles) {
      $streams += @{ Type = 'Subtitle'; Index = 2; Codec = 'subrip'; Language = 'rus'; IsExternal = $true; IsForced = $true }
      $streams += @{ Type = 'Subtitle'; Index = 3; Codec = 'webvtt'; Language = 'rus'; IsExternal = $true; IsHearingImpaired = $true }
      $streams += @{ Type = 'Subtitle'; Index = 4; Codec = 'ass'; Language = 'deu'; IsExternal = $true }
      $server.Bytes('/Subtitles/[23]/0/Stream.srt', 'text/plain', [Text.Encoding]::UTF8.GetBytes("1`n00:00:01,000 --> 00:09:00,000`nServer text`n"))
      $ass = @'
[Script Info]
ScriptType: v4.00+
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:01.00,0:09:00.00,Default,,0,0,0,,Server text
'@
      $server.Bytes('/Subtitles/4/0/Stream.ass', 'text/plain', [Text.Encoding]::UTF8.GetBytes($ass))
    }
    $films = @(& $film 110 'Harbour Bell' 10 2) + $films
    $server.Json("^GET /Items/$(& $id 110)/PlaybackInfo", (& $json @{ PlaySessionId = 'play'; MediaSources = @(@{ Id = (& $id 110); Protocol = 'File'; Type = 'Default'; VideoType = 'VideoFile'
            Container = 'mkv'; SupportsDirectPlay = $true; IsRemote = $false; RunTimeTicks = 6000000000L; Size = (Get-Item (Get-FilmPath $script:Films[0])).Length; Name = 'Harbour Bell'
            MediaStreams = $streams }) }))
    $server.Bytes("^GET /Videos/$(& $id 110)/stream", 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $script:Films[0])))
    $server.Json("^GET /Items\?ids=$(& $id 110)&", (& $page @(@{ Id = (& $id 110); Name = 'Harbour Bell'; Type = 'Movie'; MediaType = 'Video'; ParentId = (& $id 1); RunTimeTicks = 6000000000L
            MediaSources = @(@{ Id = (& $id 110); Protocol = 'File'; Type = 'Default'; Container = 'mkv'; SupportsDirectPlay = $true; IsRemote = $false }) })))
    $server.Json("^GET /UserItems/$(& $id 110)/UserData", (& $json @{ ItemId = (& $id 110); PlaybackPositionTicks = 1200000000L; PlayCount = 1; Played = $false }))
    $server.Bytes("^GET /Items/$(& $id 110)/Images/", 'image/jpeg', [IO.File]::ReadAllBytes((Join-Path $Media 'poster-2.jpg')))
  }
  if ($Refusing) { $films = @(& $film 111 'Midnight Cabaret' 95 10 @{ OfficialRating = 'XXX' }) + $films }
  $view = { param($n, $name, $kind) @{ Id = (& $id $n); Name = $name; Type = 'CollectionFolder'; CollectionType = $kind; IsFolder = $true } }
  $album = { param($n, $name, $artist, $year) @{ Id = (& $id $n); Name = $name; Type = 'MusicAlbum'; IsFolder = $true; ParentId = (& $id 2); AlbumArtists = @(@{ Name = $artist }); AlbumArtist = $artist; ProductionYear = $year; ImageTags = @{ Primary = "t$n" } } }
  $song = { param($n, $in, $number, $name, $artist, $seconds) @{ Id = (& $id $n); Name = $name; Type = 'Audio'; MediaType = 'Audio'; ParentId = (& $id $in); IndexNumber = $number; Artists = @($artist); RunTimeTicks = $seconds * 10000000L } }
  $views = @((& $view 1 'Films' 'movies'), (& $view 2 'Records' 'music'), (& $view 3 'Empty shelf' 'music'))
  if ($Refusing) {
    $views += & $view 4 'Closed shelf' 'movies'
    $server.Json("^GET /Items\?.*parentId=$(& $id 4)\b", '"Ada is not permitted to access Library Closed shelf."', 401) # as a real server says it
    $saved = @()
    foreach ($n in 301..303) {
      $file = Get-ChildItem (Join-Path $Media 'Music\Evening Tide') -Filter "0$($n - 300) *.mp3"
      $server.Json("^GET /Items/$(& $id $n)/PlaybackInfo", (& $json @{ PlaySessionId = 'song'; MediaSources = @(@{ Id = (& $id $n); Protocol = 'File'; Type = 'Default'; Container = 'mp3'
              SupportsDirectPlay = $true; IsRemote = $false; RunTimeTicks = 1200000000L; Size = $file.Length; Name = 'song'; MediaStreams = @(@{ Type = 'Audio'; Index = 0; Codec = 'mp3'; IsExternal = $false }) }) }))
      $server.Bytes("^GET /Audio/$(& $id $n)/stream", 'audio/mpeg', [IO.File]::ReadAllBytes($file.FullName))
      $saved += @{ Id = (& $id $n); Name = @('First Light', 'Slow Water', 'The Last Song')[$n - 301]; Type = 'Audio'; MediaType = 'Audio'; ParentId = (& $id 201)
        MediaSources = @(@{ Id = (& $id $n); Protocol = 'File'; Type = 'Default'; Container = 'mp3'; SupportsDirectPlay = $true; IsRemote = $false }) }
      $server.Json("^GET /Items\?ids=$(& $id $n)&", (& $page @($saved[-1])))
    }
    $server.Json('^GET /Items\?ids=[^&]+(%2C|,)', (& $page $saved))
  }
  $albums = @(
    & $album 201 'Evening Tide' 'The Harbor Trio' 2019
    & $album 202 'A Collection of Songs Recorded at the Old Lighthouse, Complete Edition' 'The Municipal Chamber Orchestra and Friends' 2021
    & $album 203 'Untitled' 'Ida Marsh' 2024
  )
  $songs = @(
    & $song 301 201 1 'First Light' 'The Harbor Trio' 184
    & $song 302 201 2 'Slow Water' 'The Harbor Trio' 241
    & $song 303 201 3 'A Very Long Name of a Song That Does Not End Before the Window Does, in Four Movements' 'The Harbor Trio' 1265
  )
  $user = '"User":{"Name":"Ada","Id":"' + (& $id 9) + '"}'
  $server.Json('^POST /Users/AuthenticateByName', "{$user,`"AccessToken`":`"token`",`"ServerId`":`"$(& $id 8)`"}")
  $server.Json('^GET /Users/Me\b', ('{"Id":"' + (& $id 9) + '","Name":"Ada"}')) # asked when a library is refused: the account itself is let in
  $server.Json('^GET /System/Info/Public', "{`"Id`":`"$(& $id 8)`",`"ServerName`":`"Shelf`",`"Version`":`"10.11.0`"}")
  $server.Json('^GET /UserViews', (& $page $views))
  $server.Json('^GET /UserItems/Resume', (& $page $films))
  foreach ($root in 1, 2) { # what is in which library
    $inside = $root -eq 1 ? '1\d\d' : '[23]\d\d'
    $server.Json("^GET /Items/0+$inside/Ancestors", (ConvertTo-Json -InputObject @($views[$root - 1]) -Depth 5 -Compress))
  }
  foreach ($n in 101..109 + 201..203) {
    $server.Bytes("^GET /Items/$(& $id $n)/Images/", 'image/jpeg', [IO.File]::ReadAllBytes((Join-Path $Media "poster-$($n % 14).jpg")))
  }
  $server.Json("^GET /Items\?.*parentId=$(& $id 3)\b", (& $page @()))
  $server.Json("^GET /Items\?.*parentId=$(& $id 2)\b.*MusicAlbum", (& $page $albums))
  $server.Json("^GET /Items\?.*parentId=$(& $id 201)\b", (& $page $songs))
  $server.Json("^GET /Items\?.*parentId=0+20\d\b", (& $page @()))
  $server.Json("^GET /Items\?.*searchTerm=tide", (& $page @($films[2])))
  $server.Json('^GET /Items\?', (& $page $films))
  $server.Json('^POST /Sessions/Logout', '', 204)
  $server
}

# What the player keeps of a sign-in. The address is of this computer, and nothing there speaks TLS.
function Save-JellyfinSignIn([int]$Port) {
  Add-Type -AssemblyName System.Security.Cryptography.ProtectedData
  $address = "https://127.0.0.1:$Port"
  $record = @{ version = 1; server = $address; server_id = [guid]::NewGuid(); user_id = [guid]::NewGuid(); device_id = [guid]::NewGuid(); token = 'token' } | ConvertTo-Json -Compress
  $session = @{ server = $address; credential = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($record)) } | ConvertTo-Json -Compress
  New-Item -ItemType Directory -Force $LocalData | Out-Null
  [IO.File]::WriteAllBytes((Join-Path $LocalData 'jellyfin-session.bin'),
    [System.Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($session), $null, 'CurrentUser'))
}

function Set-Field([string]$Id, [string]$Text, [IntPtr]$Window) {
  (Find-Id $Id $Window).GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($Text)
}

# The Jellyfin window, signed in to the server.
function Open-JellyfinSignedIn($Server) {
  $window = Open-Other 'Jellyfin'
  Set-Field 'ServerBox' "http://127.0.0.1:$($Server.Port)" $window
  Set-Field 'UserBox' 'Ada' $window
  Set-Field 'PasswordInput' 'p' $window
  Press (Find-Id 'SignInButton' $window)
  Find 'Libraries' 'Text' $window -Seconds 20 | Out-Null
  $window
}

function Write-Calls($Server) { $Server.Calls | Group-Object | ForEach-Object { Write-Line "  asked $($_.Count) x $($_.Name)" } }

# Each look of a page: both themes, both sizes of text, a wide and a narrow window.
$Looks = @(
  @{ Theme = 'Light'; Size = 100; Width = 1280; Height = 800 }, @{ Theme = 'Dark'; Size = 100; Width = 760; Height = 700 }
  @{ Theme = 'Light'; Size = 200; Width = 760; Height = 700 }, @{ Theme = 'Dark'; Size = 200; Width = 1280; Height = 800 })
$Access = 'HKCU:\Software\Microsoft\Accessibility'
function Set-TextSize([int]$Percent) {
  if (-not (Test-Path $Access)) { New-Item $Access | Out-Null }
  Set-ItemProperty $Access TextScaleFactor $Percent -Type DWord
}
function Get-LookName($Look) { "$($Look.Theme), text $($Look.Size) %, $($Look.Width)" }

function Get-Box([string]$Name, [string]$Type, [IntPtr]$Window) { (Find $Name $Type $Window).Current.BoundingRectangle }

# The notice of a machine without an engine takes a third of a small window.
function Close-Notice {
  if (-not (Test-Shown "This machine's graphics driver*" 'Text' $MainWindow)) { return }
  Press (Find-All 'Close' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
  Wait-Gone "This machine's graphics driver*" 'Text'
}

# The scroll bar of Home, by default at its end. What is out of sight has no place for UI Automation.
function Move-HomeToEnd([double]$Percent = 100) {
  $scroll = (Find-Id 'VariationAScroll' $MainWindow).GetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern)
  if ($scroll.Current.VerticallyScrollable) { $scroll.SetScrollPercent([System.Windows.Automation.ScrollPattern]::NoScroll, $Percent); Start-Sleep -Milliseconds 500 }
}

function Assert-Apart([string]$What, [System.Windows.Rect]$One, [System.Windows.Rect]$Other) {
  $both = [System.Windows.Rect]::Intersect($One, $Other)
  Assert ($both.IsEmpty -or $both.Width -le 1 -or $both.Height -le 1) "$What is covered: $One and $Other."
}

# --- the run ---------------------------------------------------------------------------------------------------
Write-Line "Windows $([Environment]::OSVersion.Version), app $((Get-Item $App).VersionInfo.ProductVersion)"
Write-Line "Screen: $([Desk]::Resolution(1920, 1080)); now $([System.Windows.Forms.SystemInformation]::VirtualScreen)"
# Nothing the player does here may reach a server.
foreach ($program in 'OkPlayer.exe', 'yt-dlp.exe', 'deno.exe', 'ffmpeg.exe') {
  New-NetFirewallRule -DisplayName "OK Player UI check, $program" -Direction Outbound -Program (Join-Path (Split-Path $App) $program) -Action Block | Out-Null
}
New-Media
$FilmMenu = 'Resume', 'Play from start', 'Play Next', 'Show in History', 'Remove from history'
$OnlineMenu = 'Resume', 'Play from start', 'Play Next', 'Save Video…', 'Show in History', 'Remove from history'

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
  Step 'a menu that is asked for while it is open, and at once after it closed' {
    $more = Find "More actions, $($Films[0])" 'Button'
    foreach ($turn in 1..5) { Press $more; Start-Sleep -Milliseconds 40 }
    Assert-Menu $FilmMenu
    Send-Key 'Esc'
    Press $more
    Assert-Menu $FilmMenu
    Close-Menu
  }
  Step 'three hundred menus need no more memory than one hundred' {
    $more = Find "More actions, $($Films[0])" 'Button'
    $used = foreach ($hundred in 1..3) {
      foreach ($turn in 1..100) { Press $more; Start-Sleep -Milliseconds 60; [Desk]::Key(27, $false, $false); [Desk]::Key(27, $true, $false); Start-Sleep -Milliseconds 60 }
      Start-Sleep -Seconds 2
      $Player.Refresh()
      [Math]::Round($Player.PrivateMemorySize64 / 1MB)
    }
    Write-Line "  after 100, 200 and 300: $($used -join ', ') MB"
    Assert ($used[2] - $used[0] -lt 60) "It grew from $($used[0]) to $($used[2]) MB."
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
  Step 'Home and History have the same time left for a film' {
    $left = {
      param($Names)
      $texts = @(Find-All '' 'Text' $MainWindow | ForEach-Object { $_.Current.Name })
      foreach ($name in $Names) {
        $at = [array]::IndexOf($texts, $name)
        # History has the time after the name, a card of Home before it.
        $found = $texts[[Math]::Max(0, $at - 1)..($at + 4)] | Where-Object { $_ -match ' left$' } | Select-Object -First 1
        "$name $found"
      }
    }
    $names = @($Films[0], 'A walk by the sea', $Films[1], $Films[2])
    $onHome = @((& $left @($Films[0]))) + @(foreach ($name in $names | Select-Object -Skip 1) { (Find "$name, *" 'Button').Current.Name -replace ',' })
    Press (Find 'History' 'Button')
    Find "More, $($Films[0])" 'Button' | Out-Null
    $list = @(foreach ($name in $names) {
        $all = @(Find-All '' 'Text' $MainWindow | ForEach-Object { $_.Current.Name })
        $at = [array]::IndexOf($all, $name)
        "$name $($all[$at..($at + 4)] | Where-Object { $_ -match ' left$' } | Select-Object -First 1)"
      })
    Save-Picture 'the time left in History'
    Press (Find 'Home' 'Button')
    Find '+* more' 'Button' | Out-Null
    Write-Line "  Home: $($onHome -join '; ')"
    Write-Line "  History: $($list -join '; ')"
    Assert (($onHome -join '|') -eq ($list -join '|')) "Home: $($onHome -join '; '). History: $($list -join '; ')."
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
  Step 'the search has one cross, with the focus and without it' {
    Set-Search 'film'
    $box = Find-Id 'SearchBox' $MainWindow
    $box.SetFocus()
    Start-Sleep -Milliseconds 500
    Save-Picture 'search with the focus'
    Save-Tree 'search with the focus'
    Assert (-not (Test-Shown 'Clear search' 'Button')) 'The button of the page stands beside the one of the text box.'
    (Find 'Show all' 'Button').SetFocus()
    Find 'Clear search' 'Button' -Seconds 3 | Out-Null
    Save-Picture 'search without the focus'
    Press (Find 'Clear search' 'Button')
    Wait-For 'the search to be empty' { -not (Test-Shown 'Clear search' 'Button') } 3 | Out-Null
    Find "More, $($Films[3])" 'Button' | Out-Null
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
    Wait-Focus "More, $($Films[2])"
    Assert (-not (Test-Path $film)) 'The film is still in its folder.'
    Assert (Test-Path $beside) 'The subtitles beside it are gone.'
    Wait-For 'the entry to leave history.json' { -not (Read-History).ContainsKey($film) } 5 | Out-Null
  }
  foreach ($layout in 'list', 'grid') {
    Step "Move to Trash and Remove from history give the focus to the next entry, as a $layout" {
      Set-Size $MainWindow 1440 760
      Press (Find "Show as $layout" 'Button')
      Start-Sleep -Milliseconds 600
      $first = $layout -eq 'list' ? 4 : 7
      $name = $Films[$first] # the question asks about it
      & $ask
      Press (Find 'Move to Trash' 'Button')
      Wait-Gone "More, $name" 'Button'
      Save-Picture "the focus after Move to Trash as a $layout"
      Wait-Focus "More, $($Films[$first + 1])"
      Send-Key 'Enter'
      Press (Find 'Remove from history' 'MenuItem')
      Wait-Gone "More, $($Films[$first + 1])" 'Button'
      Save-Picture "the focus after Remove as a $layout"
      Wait-Focus "More, $($Films[$first + 2])"
    }
  }
  Step 'the last entry goes: the one before it gets the focus' {
    Press (Find 'Show as list' 'Button')
    $rows = @(Wait-For 'the list' { $all = @(Find-All 'More, *' 'Button' $MainWindow); if ($all.Count -gt 5) { , $all } })
    $rows[-1].SetFocus()
    $before = $rows[-2].Current.Name
    Press $rows[-1]
    Press (Find 'Remove from history' 'MenuItem')
    Wait-Focus $before
  }
  $name = $Films[1]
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
    Step 'every page says that changes are not saved yet' {
      foreach ($page in 'Appearance', 'Playback', 'Subtitles', 'Video', 'Audio', 'Integration', 'Advanced', 'About') {
        Select-Page $page $settings
        Find "Your settings can't be read right now and are kept as they are. Changes*" 'Text' $settings -Seconds 3 | Out-Null
        Find 'Try again' 'Button' $settings -Seconds 3 | Out-Null
        if ($page -in 'Playback', 'About') { Save-Picture "$page while the settings are in use" $settings }
      }
      Select-Page 'Shortcuts' $settings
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

  # The same on a page with switches: what the viewer changed meanwhile stays, the others show what is in the file.
  $toggle = [System.Windows.Automation.TogglePattern]::Pattern
  New-Profile
  $saved = Get-Content $file -Raw | ConvertFrom-Json -AsHashtable
  $saved.playback = @{ hide_controls_when_paused = $false; resume = $true }
  $saved | ConvertTo-Json -Depth 5 | Set-Content $file
  $held = [IO.File]::Open($file, 'Open', 'Read', 'None')
  try {
    Start-Player
    Press (Find 'Settings' 'Button')
    $settings = Wait-Window 'Settings*'
    Select-Page 'Playback' $settings
    Step 'Playback has the defaults while the settings are in use' {
      Assert ((Find-Id 'HidePausedToggle' $settings).GetCurrentPattern($toggle).Current.ToggleState -eq 'On') 'It knows what is in the file.'
      (Find-Id 'ResumeToggle' $settings).GetCurrentPattern($toggle).Toggle()
      Start-Sleep -Seconds 1
      Find 'Try again' 'Button' $settings | Out-Null
    }
  } finally { $held.Dispose() }
  Step 'Try again on Playback shows the settings of the viewer' {
    Press (Find 'Try again' 'Button' $settings)
    Wait-For 'the line to go' { -not (Test-Shown 'Your settings can*' 'Text' $settings) } 5 | Out-Null
    Save-Picture 'Playback after Try again' $settings
    Assert (-not (Test-Shown 'Try again' 'Button' $settings)) 'The button is still there.'
    Assert ((Find-Id 'HidePausedToggle' $settings).GetCurrentPattern($toggle).Current.ToggleState -eq 'Off') 'The page still has the default.'
    Assert ((Find-Id 'ResumeToggle' $settings).GetCurrentPattern($toggle).Current.ToggleState -eq 'Off') 'The change is lost.'
    $now = (Get-Content $file -Raw | ConvertFrom-Json).playback
    Assert (-not $now.hide_controls_when_paused -and -not $now.resume) 'The file does not have both.'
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
  New-Profile -Playlists
  Start-Player
  $engine = Get-Engine
  if ($engine -eq 'ready') { Skip 'a player without its engine' 'The engine has started here.'; return }
  Write-Line "  $engine"
  $notice = "This machine's graphics driver*"
  $elsewhere = 'Nothing can play on this machine. The main window of OK Player says why.'
  $close = { # not the button of the window, which is above it
    if (-not (Test-Shown $notice 'Text')) { return }
    Press (Find-All 'Close' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
    Wait-Gone $notice 'Text'
  }
  Step 'Home says why nothing plays' { Find $notice 'Text' | Out-Null; Save-Picture 'the notice' }
  foreach ($width in 1440, 760) {
    Step "the notice stands above Home and covers nothing, at a width of $width" {
      Set-Size $MainWindow $width 760
      Save-Picture "the notice $width"
      $box = (Find-Id 'EngineNotice' $MainWindow).Current.BoundingRectangle
      $top = (Find-All 'Home' 'Text' $MainWindow | Select-Object -First 1).Current.BoundingRectangle.Y
      $text = (Find $notice 'Text').Current.BoundingRectangle
      Write-Line "  the notice ends at $($box.Bottom), its text is $($text.Height) high, Home begins at $top"
      Assert ($box.Bottom -le $top) 'It covers the title of Home.'
      Assert ($text.Bottom -le $box.Bottom) 'Its text is cut off.'
    }
  }
  Step 'a short message appears below the notice' {
    Set-Size $MainWindow 760 760
    Open-ByRightClick (Find "$($Films[1])*" 'Button')
    Remove-ByMenu
    $toast = Wait-For 'the message' { Find-All '*emoved*' 'Text' $MainWindow | Select-Object -First 1 } 4
    $box = (Find-Id 'EngineNotice' $MainWindow).Current.BoundingRectangle
    Save-Picture 'a message below the notice'
    Assert ($toast.Current.BoundingRectangle.Y -ge $box.Bottom) "The message is at $($toast.Current.BoundingRectangle.Y) and the notice ends at $($box.Bottom)."
  }
  Step 'Home moves up when the notice is closed' {
    Set-Size $MainWindow 1440 760
    $before = (Find-All 'Home' 'Text' $MainWindow | Select-Object -First 1).Current.BoundingRectangle.Y
    & $close
    Start-Sleep -Milliseconds 500
    Save-Picture 'Home without the notice'
    $after = (Find-All 'Home' 'Text' $MainWindow | Select-Object -First 1).Current.BoundingRectangle.Y
    Write-Line "  Home began at $before and begins at $after"
    Assert ($after -lt $before - 40) 'An empty place is left.'
  }
  Step 'playing from Home brings the notice back' {
    & $close
    Press (Find "Resume, $($Films[0])" 'Button')
    Find $notice 'Text' -Seconds 5 | Out-Null
    Save-Picture 'Resume on Home'
    Find "Resume, $($Films[0])" 'Button' | Out-Null
  }
  Step 'the short message stays below a notice that has come back' {
    & $close
    Press (Find "Resume, $($Films[0])" 'Button')
    $toast = Find 'Playback is unavailable on this machine*' 'Text' $MainWindow -Seconds 3
    Start-Sleep -Milliseconds 300
    $at = $toast.Current.BoundingRectangle.Y
    $box = (Find-Id 'EngineNotice' $MainWindow).Current.BoundingRectangle
    Write-Line "  the message is at $at, the notice ends at $($box.Bottom)"
    Assert ($at -ge $box.Bottom) "The message is at $at, on the notice, which ends at $($box.Bottom)."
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
    try { Find $elsewhere 'Text' $music -Seconds 3 | Out-Null } finally { Close-Window $music }
  }
  Step 'a playlist of the Playlists window says it too, by Play and by Enter' {
    $lists = Open-Playlists
    Select-Playlist 'Friday films' $lists
    Press (Find 'Play this playlist' 'Button' $lists)
    try {
      Find $elsewhere 'Text' $lists -Seconds 3 | Out-Null
      Save-Picture 'Play in Playlists' $lists
      Start-Sleep -Seconds 5
      Assert (-not (Test-Shown $elsewhere 'Text' $lists)) 'The message stays.'
      (Find 'Friday films, *' 'ListItem' $lists).SetFocus()
      Send-Key 'Enter'
      Find $elsewhere 'Text' $lists -Seconds 3 | Out-Null
    } finally { Close-Window $lists }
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

$NoNote = '1 playlist with Jellyfin titles is hidden. Sign in to Jellyfin to see it.'

Scenario 'playlists-empty' {
  New-Profile
  Start-Player
  $window = Open-Playlists
  Step 'an empty window says how to begin' {
    Find 'No saved playlists' 'Text' $window | Out-Null
    Find 'Save the current queue, or add a playlist from YouTube.' 'Text' $window | Out-Null
    Assert (-not (Test-Shown 'Search playlists and tracks' '' $window)) 'There is a search with nothing to search.'
    Save-Picture 'no playlists' $window
    Save-Tree 'no playlists'
    Write-Nameless 'Playlists, empty' $window
  }
  Step 'Save queue without a queue says why it cannot' {
    Press (Find 'Save the current queue as a playlist' 'Button' $window)
    Find 'Open something in the player, then try again.' 'Text' $window | Out-Null
    Assert (-not (Test-Shown 'Reload' 'Button' $window)) 'Reload is offered, and cannot help.'
    Save-Picture 'Save queue without a queue' $window
  }
  Step 'the empty window in a narrow size' { Set-Size $window 760 700; Save-Picture 'no playlists 760x700' $window }
  Step 'the menu opens the same window again' {
    $again = Open-Playlists
    Assert ($again -eq $window) 'It is another window.'
  }
  if ((Get-Engine) -ne 'ready') {
    Skip 'Save queue asks for a name' 'There is a queue only when something plays.'
    Skip 'Replace with current queue' 'There is a queue only when something plays.'
    Skip 'Playlists in the menu of the control bar' 'The control bar is there only when something plays.'
  }
}

Scenario 'playlists' {
  New-Profile -Playlists
  Start-Player
  $window = Open-Playlists
  Step 'the playlists are listed, and those of another account are not named' {
    Find 'Friday films, *' 'ListItem' $window | Out-Null
    Save-Picture 'the playlists' $window
    Save-Tree 'the playlists'
    Write-Line "  $((Get-Rows 'PlaylistList' $window) -join ' | ')"
    Find $NoNote 'Text' $window | Out-Null
    Assert (@(Get-Rows 'PlaylistList' $window).Count -eq 4) 'There are not four playlists.'
    Assert (-not (Test-Shown '*Hidden from others*' '' $window)) 'It is named.'
    Write-Nameless 'Playlists' $window
  }
  Step 'a playlist shows its tracks, and which file is gone' {
    Select-Playlist 'Friday films' $window
    Find 'File not found' 'Text' $window | Out-Null
    $rows = Get-Rows 'EntryList' $window
    Write-Line "  $($rows -join ' | ')"
    Save-Picture 'a playlist' $window
    Save-Tree 'a playlist'
    Assert (($rows -join '|') -eq "$($Films[4]), This PC|Moved Away, This PC, File not found|$($Films[5]), This PC") "The tracks are called '$($rows -join '|')'."
    Write-Nameless 'Playlists, a playlist' $window
  }
  Step 'playing the file that is gone says so' {
    Press (Find 'Play from Moved Away' 'Button' $window)
    Find '*Moved Away*cannot be opened*' 'Text' $window | Out-Null
    Assert (-not (Test-Shown 'Reload' 'Button' $window)) 'Reload is offered, and cannot help.'
    Save-Picture 'a track that is gone' $window
  }
  Step 'Enter on a track plays from there' {
    (Find "$($Films[5]), This PC" 'ListItem' $window).SetFocus()
    Send-Key 'Enter'
    # Without an engine the window answers with why nothing plays; with one the film is open.
    if ((Get-Engine) -ne 'ready') { Find 'Nothing can play on this machine.*' 'Text' $window -Seconds 4 | Out-Null }
    Save-Picture 'Enter on a track' $window
  }
  Step 'Enter on a track that is gone says so' {
    (Find 'Moved Away, *' 'ListItem' $window).SetFocus()
    Send-Key 'Enter'
    Find '*Moved Away*cannot be opened*' 'Text' $window | Out-Null
  }
  Step 'the options of a playlist' {
    Press (Find 'Playlist options' 'Button' $window)
    Assert-Menu @('Replace with current queue…', 'Rename…', 'Remove…')
    Save-Picture 'the options' $window
    Close-Menu
  }
  Step 'the search finds a playlist by a track' {
    (Find 'Mixed evening, *' 'ListItem' $window).SetFocus()
    Send-Key 'Ctrl+F'
    Send-Text 'walk by'
    Wait-For 'one playlist' { @(Get-Rows 'PlaylistList' $window).Count -eq 1 } 5 | Out-Null
    Save-Picture 'the search' $window
    Find 'Mixed evening, *' 'ListItem' $window | Out-Null
  }
  Step 'a search without results says so, and an empty one lists all' {
    Send-Text 'zzz'
    Find 'No matching playlists' 'Text' $window | Out-Null
    Save-Picture 'no matching playlists' $window
    Send-Key 'Ctrl+A'
    Send-Key 'Del'
    Wait-For 'all four playlists' { @(Get-Rows 'PlaylistList' $window).Count -eq 4 } 5 | Out-Null
  }
  Step 'a playlist of YouTube that cannot be read says why' {
    Select-Playlist 'From the author' $window
    Save-Picture 'reading a YouTube playlist' $window
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $said = Wait-For 'the outcome' { Find-All 'Could not read this playlist*' 'Text' $window | Select-Object -First 1 } 90
    Write-Line "  after $([int]$watch.Elapsed.TotalSeconds) s: $($said.Current.Name)"
    Assert (Test-Shown 'Reload' 'Button' $window) 'Reload is not offered.'
    Save-Picture 'a YouTube playlist without a network' $window
    Save-Tree 'a YouTube playlist without a network'
  }
}

Scenario 'playlists-change' {
  New-Profile -Playlists
  Start-Player
  $window = Open-Playlists
  $row = { param($Name) $item = Find "$Name, *" 'ListItem' $window; $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select(); $item.SetFocus() }
  Step 'F2 asks for a name, and Enter saves it' {
    & $row 'Friday films'
    Send-Key 'F2'
    Find 'Rename playlist' '' $window | Out-Null
    Wait-Focus 'Playlist name'
    Save-Picture 'Rename' $window
    Save-Tree 'Rename'
    Send-Text 'saturday films'
    Send-Key 'Enter'
    Find 'saturday films, *' 'ListItem' $window | Out-Null
    Find 'Renamed' 'Text' $window | Out-Null
    Save-Picture 'after Rename' $window
    Assert ('saturday films' -in (Read-Playlists)) "The file has '$((Read-Playlists) -join ', ')'."
    Wait-Focus 'saturday films, *'
  }
  Step 'a name cannot be empty' {
    & $row 'saturday films'
    Send-Key 'F2'
    Wait-Focus 'Playlist name'
    Send-Key 'Ctrl+A'; Send-Key 'Del'
    Assert (-not (Find 'Rename' 'Button' $window).Current.IsEnabled) 'It can be saved.'
    $look = Get-Contrast (Find 'Rename' 'Button' $window)
    Write-Line ('  a main button that cannot be pressed: {0} on {1} ({2:n1})' -f $look.Text.Name, $look.Ground.Name, $look.Ratio)
    Save-Picture 'an empty name' $window
    Send-Key 'Esc'
    Wait-Gone 'Rename playlist' ''
    Wait-Focus 'saturday films, *'
  }
  Step 'Del asks first, and Enter means Cancel' {
    & $row 'saturday films'
    Send-Key 'Del'
    Find 'Remove playlist from your library?' '' $window | Out-Null
    Wait-Focus 'Cancel'
    Save-Picture 'Remove' $window
    Send-Key 'Enter'
    Wait-Gone 'Remove playlist from your library?' ''
    Assert ('saturday films' -in (Read-Playlists)) 'It was removed.'
  }
  Step 'Remove takes the playlist away and leaves the films' {
    & $row 'Mixed evening'
    Send-Key 'Del'
    Press (Find 'Remove' 'Button' $window)
    Wait-Gone 'Mixed evening, *' 'ListItem'
    Start-Sleep -Milliseconds 500
    Save-Picture 'after Remove' $window
    Assert ('Mixed evening' -notin (Read-Playlists)) 'It is still in the file.'
    Assert ('Hidden from others' -in (Read-Playlists)) 'The hidden playlist is lost.'
    Assert (Test-Path (Get-FilmPath $Films[6])) 'A film was deleted.'
    $focus = Get-Focus
    Write-Line "  the focus is on '$($focus ? $focus.Current.Name : 'nothing')' ($($focus ? $focus.Current.ControlType.ProgrammaticName : ''))"
    Assert ($focus -and $focus.Current.Name -in (Get-Rows 'PlaylistList' $window)) "The focus is on '$($focus ? $focus.Current.Name : 'nothing')' and not in the list."
  }
  Step 'Rename from the menu works as F2' {
    Select-Playlist 'From the author' $window
    Press (Find 'Playlist options' 'Button' $window)
    Press (Find 'Rename…' 'MenuItem')
    Wait-Focus 'Playlist name'
    Send-Key 'Esc'
    Wait-Gone 'Rename playlist' ''
  }
  $private = { Open-ByRightClick (Find 'Pick up where you left off*' 'Text' $MainWindow); $item = Wait-For 'Private session' { Find-All 'Private session' '' | Select-Object -First 1 }
    $item.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle(); Start-Sleep -Seconds 1 }
  Step 'a private session hides the playlists, and its end brings them back' {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    & $private
    [Desk]::SetForegroundWindow($window) | Out-Null
    Find 'Playlists are hidden' 'Text' $window | Out-Null
    Save-Picture 'a private session' $window
    Save-Tree 'a private session'
    foreach ($name in 'saturday films*', "$LongName*", 'From the author*', $NoNote, 'Save the current queue as a playlist') { Assert (-not (Test-Shown $name '' $window)) "'$name' is shown." }
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    & $private
    Find 'saturday films, *' 'ListItem' $window | Out-Null
  }
  Step 'a private session closes a question that names a playlist' {
    [Desk]::SetForegroundWindow($window) | Out-Null
    & $row 'saturday films'
    Send-Key 'Del'
    Find 'Remove playlist from your library?' '' $window | Out-Null
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    & $private
    Assert (-not (Test-Shown '*saturday films*' '' $window)) 'The name is still on the screen.'
    Save-Picture 'a question and a private session' $window
  }
}

Scenario 'playlists-link' {
  New-Profile -Playlists
  Start-Player
  $window = Open-Playlists
  $address = { Wait-For 'the field for the link' { Find-All 'Link of the playlist' 'Edit' $window | Select-Object -First 1 } 5 }
  $type = { param($Text) (& $address).GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($Text); Start-Sleep -Milliseconds 300 }
  Step 'Add YouTube playlist asks for a link' {
    Press (Find 'Add YouTube playlist…' 'Button' $window)
    & $address | Out-Null
    Wait-Focus 'Link of the playlist'
    Save-Picture 'Add YouTube playlist' $window
    Save-Tree 'Add YouTube playlist'
    foreach ($name in 'Show tracks', 'Save link', 'Save copy') { Assert (-not (Find $name 'Button' $window).Current.IsEnabled) "'$name' can be pressed." }
  }
  Step 'a link that is not of a playlist is refused' {
    & $type 'https://www.youtube.com/watch?v=okplayertst'
    Press (Find 'Show tracks' 'Button' $window)
    Find 'This is not the link of a YouTube playlist*' 'Text' $window | Out-Null
    Save-Picture 'not a playlist' $window
  }
  Step 'without a network it says why, and nothing can be saved' {
    & $type $ListUrl
    Press (Find 'Show tracks' 'Button' $window)
    Find 'Stop' 'Button' $window -Seconds 3 | Out-Null
    Save-Picture 'reading the playlist' $window
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $said = Wait-For 'the outcome' { Find-All 'Could not read*' 'Text' $window | Select-Object -First 1 } 90
    Write-Line "  after $([int]$watch.Elapsed.TotalSeconds) s: $($said.Current.Name)"
    Save-Picture 'no network' $window
    Assert (-not (Find 'Save link' 'Button' $window).Current.IsEnabled) 'It can be saved.'
    Assert ($said.Current.Name -match 'network|internet|connection') "The network is not named: '$($said.Current.Name)'"
  }
  Step 'Stop ends the lookup and its program' {
    Press (Find 'Show tracks' 'Button' $window)
    Press (Find 'Stop' 'Button' $window -Seconds 3)
    Find 'Show tracks' 'Button' $window -Seconds 3 | Out-Null
    Wait-For 'yt-dlp to end' { -not (Get-Process yt-dlp -ErrorAction Ignore) } 10 | Out-Null
  }
  Step 'Cancel during a lookup ends it too, and saves nothing' {
    $before = (Read-Playlists) -join '|'
    Press (Find 'Show tracks' 'Button' $window)
    Find 'Stop' 'Button' $window -Seconds 3 | Out-Null
    Press (Find 'Cancel' 'Button' $window)
    Wait-Gone 'Link of the playlist' 'Edit'
    Wait-For 'yt-dlp to end' { -not (Get-Process yt-dlp -ErrorAction Ignore) } 10 | Out-Null
    Assert (((Read-Playlists) -join '|') -eq $before) 'The playlists have changed.'
  }
}

Scenario 'playlists-look' {
  $personal = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  foreach ($case in @('Light', 1, 100), @('Dark', 0, 100), @('Dark', 1, 100), @('Light', 1, 200)) {
    $theme, $light, $size = $case
    $how = "$theme on $($light ? 'light' : 'dark')$($size -eq 200 ? ', large text' : '')"
    Set-ItemProperty $personal AppsUseLightTheme $light -Type DWord
    Set-ItemProperty $access TextScaleFactor $size -Type DWord
    New-Profile -Theme $theme -Playlists
    Start-Player
    $window = Open-Playlists
    Step "${how}: the window, wide and narrow" {
      Select-Playlist 'Friday films' $window
      Save-Picture "$how" $window
      Assert-Caption 'Playlists' $window
      Select-Playlist $LongName $window
      Save-Picture "$how, a long name" $window
      Set-Size $window 760 700
      Save-Picture "$how 760x700" $window
      $frame = [Desk]::FrameOf($window)
      foreach ($name in 'Add YouTube playlist…', 'Save the current queue as a playlist', 'Play this playlist', 'Playlist options') {
        $box = (Find $name 'Button' $window).Current.BoundingRectangle
        Assert (-not $box.IsEmpty -and $box.Right -le $frame.Right -and $box.X -ge $frame.Left) "'$name' is cut off: $box in $($frame.Left)-$($frame.Right)."
      }
      $title = Find-All 'Playlists' 'Text' $window | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -First 1
      Assert ($title.Current.BoundingRectangle.Right -le (Find 'Add YouTube playlist…' 'Button' $window).Current.BoundingRectangle.X) 'The title is under a button.'
    }
    if ($size -eq 100) {
      Step "${how}: the search and the buttons are in one row" {
        $tops = 'Search playlists and tracks', 'Add YouTube playlist…', 'Save the current queue as a playlist' | ForEach-Object { (Find $_ '' $window).Current.BoundingRectangle.Y }
        Assert (($tops | Measure-Object -Maximum -Minimum | ForEach-Object { $_.Maximum - $_.Minimum }) -le 4) "They begin at $($tops -join ', ')."
      }
    }
    if ($size -eq 200) {
      Step "${how}: the buttons above the list are shown whole" {
        $faults = foreach ($name in 'Add YouTube playlist…', 'Save the current queue as a playlist') {
          $box = (Find $name 'Button' $window).Current.BoundingRectangle
          Write-Line "  ${name}: $($box.Width) x $($box.Height)"
          if ($box.Width -le 100) { "'$name' is $($box.Width) wide: its text is cut off." }
          if ($box.Height -lt 34) { "'$name' is $($box.Height) high, less than its text." }
        }
        Assert (-not $faults) ($faults -join ' ')
      }
    }
    Step "${how}: a question" {
      Press (Find 'Playlist options' 'Button' $window)
      Press (Find 'Remove…' 'MenuItem')
      Find 'Remove playlist from your library?' '' $window | Out-Null
      Save-Picture "$how, a question" $window
      Send-Key 'Esc'
    }
    Step "${how}: Add YouTube playlist" {
      Press (Find 'Add YouTube playlist…' 'Button' $window)
      Find 'Show tracks' 'Button' $window | Out-Null
      Save-Picture "$how, Add YouTube playlist" $window
      Send-Key 'Esc'
    }
    Stop-Player
  }
  Remove-ItemProperty $access TextScaleFactor
  Set-ItemProperty $personal AppsUseLightTheme 1 -Type DWord
}

Scenario 'library-empty' {
  New-Library
  New-Profile
  Start-Player
  $window = Open-Library
  Step 'the list of folders works in the built app, and an empty one says how to begin' {
    Find 'No folders yet' 'Text' $window | Out-Null
    Save-Picture 'no folders' $window
    Save-Tree 'no folders'
    Assert (-not (Test-Shown '*cannot be used now*' '' $window)) 'The list cannot be used.'
    Write-Nameless 'Library, empty' $window
  }
  Step 'the picker of Windows adds a folder' {
    Press (Find-All 'Add folder…' 'Button' $window | Select-Object -Last 1)
    Start-Sleep -Seconds 3
    Save-Picture 'the picker' -Screen
    if (Test-Shown 'The folder could not be added.' 'Text' $window) {
      (Read-Logs) -split "`n" | Where-Object { $_ -match 'picker' } | Select-Object -First 2 | ForEach-Object { Write-Line "  LOG $_" }
      throw 'The picker did not open.'
    }
    $picker = [Desk]::GetForegroundWindow()
    Write-Line "  in front: $([Desk]::ClassOf($picker)) '$([Desk]::TitleOf($picker))'"
    Assert ($picker -ne $window) 'No picker is in front.'
    Set-Clipboard $Mine
    Send-Key 'Ctrl+V'
    Send-Key 'Enter'
    Start-Sleep -Seconds 2
    if ([Desk]::GetForegroundWindow() -eq $picker) { Send-Key 'Enter'; Start-Sleep -Seconds 1 }
    Save-Picture 'after the picker' -Screen
    Find 'My videos, *' 'ListItem' $window | Out-Null
    Assert ((Read-Folders) -contains $Mine) "The file has '$((Read-Folders) -join ', ')'."
  }
  Skip 'Library in the menu of the control bar' 'The control bar is there only when something plays.'
}

Scenario 'library' {
  New-Library
  subst X: $Mine
  $share = '\\localhost\' + $Nothing.Substring(0, 1) + '$' + $Mine.Substring(2)
  $shared = Test-Path $share
  Write-Line "  $share answers: $shared"
  $all = @($Mine, $Nothing, $Gone, 'X:\') + @($shared ? $share : @())
  New-Profile -Folders $all
  Start-Player
  $window = Open-Library
  $entry = { param($Name) Find $Name 'ListItem' $window }
  $title = { param($Name) Wait-For "the folder '$Name'" { $text = Find-Id 'PageTitle' $window; $text.Current.Name -eq $Name } 5 | Out-Null }
  $folder = { param($Name) $item = Find $Name 'ListItem' $window; $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select(); $item.SetFocus(); Start-Sleep -Milliseconds 500 }
  Step 'the folders are listed, each with its state' {
    Find 'My videos, *4 videos' 'ListItem' $window | Out-Null
    Wait-For 'all to be read' { -not ((Get-Rows 'FolderList' $window) -match 'Reading|Waiting') } 20 | Out-Null
    $rows = Get-Rows 'FolderList' $window
    Write-Line "  $($rows -join ' | ')"
    Save-Picture 'the folders' $window
    Save-Tree 'the folders'
    Write-Nameless 'Library' $window
    Assert ($rows.Count -eq $all.Count) "There are $($rows.Count) folders."
    foreach ($wanted in 'Empty folder, No videos', 'Gone folder, Not found', 'X:\, *4 videos*') { Assert ($rows -like $wanted) "'$wanted' is not there." }
    if ($shared) { Assert (@($rows -like 'My videos, *4 videos*').Count -eq 2) 'The folder of the server was not read.' }
  }
  if (-not $shared) { Skip 'a folder of a server' 'The share of this machine does not answer.' }
  Step 'folders come first, then videos by their numbers, and dead links say why' {
    & $folder 'My videos, *'
    $rows = Get-Rows 'EntryList' $window
    Write-Line "  $($rows -join ' | ')"
    Save-Picture 'a folder' $window
    Assert (($rows -like 'Clip*') -join '|' -eq 'Clip 2.mkv, video|Clip 10.mkv, video') 'The videos are out of order.'
    Assert ($rows -like 'Trips, folder, 2 videos') 'The folder is not listed.'
    Assert (@($rows -like 'Dead*not opened*').Count -ge 1) 'A dead link is not named.'
    Assert (-not ($rows -like 'notes*')) 'A text is listed.'
  }
  Step 'Enter goes into a folder, with the focus on the first entry' {
    (& $entry 'Trips, folder*').SetFocus()
    Send-Key 'Enter'
    & $title 'Trips'
    Wait-Focus 'Deep, folder*'
    Save-Picture 'in a folder' $window
    Send-Key 'Enter'
    & $title 'Deep'
    Wait-Focus 'Inner.mkv, video'
  }
  Step 'Backspace goes up, with the focus on the folder that was left' {
    Send-Key 'Back'
    & $title 'Trips'
    Wait-Focus 'Deep, folder*'
    Send-Key 'Back'
    & $title 'My videos'
    Wait-Focus 'Trips, folder*'
  }
  Step 'Enter on a video plays it, or says why nothing plays' {
    (& $entry 'Clip 2.mkv, video').SetFocus()
    Send-Key 'Enter'
    if ((Get-Engine) -ne 'ready') {
      Find 'Nothing can play on this machine.*' 'Text' $window -Seconds 4 | Out-Null
      Save-Picture 'Enter on a video' $window
      return
    }
    Find 'Clip 2*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Save-Picture 'Enter on a video' $MainWindow
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'X' # it is closed: the steps after this one need Home
    Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null
    [Desk]::SetForegroundWindow($window) | Out-Null
  }
  Step 'a dead link says why it does not open' {
    (Find-All 'Dead*' 'ListItem' $window | Select-Object -First 1).SetFocus()
    Send-Key 'Enter'
    Find '*Dead*did not open*' 'Text' $window -Seconds 4 | Out-Null
    Save-Picture 'a dead link' $window
  }
  Step 'an empty folder and one that is gone say so' {
    & $folder 'Empty folder, *'
    Find 'There are no videos in this folder.' 'Text' $window | Out-Null
    Save-Picture 'an empty folder' $window
    & $folder 'Gone folder, *'
    Find 'This folder is not there any more. It may have been moved or renamed.' 'Text' $window | Out-Null
    Save-Picture 'a folder that is gone' $window
  }
  Step 'F5 finds a new video' {
    & $folder 'My videos, *'
    $new = Join-Path $Mine 'Clip 11.mkv'
    New-Item -ItemType HardLink $new -Target (Get-FilmPath $Films[0]) | Out-Null
    Send-Key 'F5'
    & $entry 'Clip 11.mkv, video' | Out-Null
    Remove-Item $new
    Send-Key 'F5'
    Wait-Gone 'Clip 11.mkv, video' 'ListItem'
  }
  Step 'Ctrl+F searches all folders; Backspace and Del change the text alone' {
    Send-Key 'Ctrl+F'
    Send-Text 'innerx'
    Find 'No matching videos' 'Text' $window | Out-Null
    Send-Key 'Back'
    Find 'Inner.mkv, video*' 'ListItem' $window | Out-Null
    Save-Picture 'the search' $window
    $before = @(Get-Rows 'FolderList' $window).Count
    $text = { (Find-All 'Search videos in all folders' 'Edit' $window | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current.Value }
    Send-Key 'Home'
    Send-Key 'Del'
    Start-Sleep -Milliseconds 400
    Assert ((& $text) -eq 'nner') "The field has '$(& $text)'."
    Assert (@(Get-Rows 'FolderList' $window).Count -eq $before) 'Del has removed a folder.'
    Send-Key 'Ctrl+A'
    Send-Key 'Del'
    & $title 'My videos'
  }
  Step 'Del takes a folder off the list, and the next one gets the focus' {
    & $folder 'Empty folder, *'
    Send-Key 'Del'
    Wait-Gone 'Empty folder, *' 'ListItem'
    Find '*Empty folder*is no longer in the library.*' 'Text' $window | Out-Null
    Save-Picture 'after Del' $window
    Assert ($Nothing -notin (Read-Folders)) 'It is still in the file.'
    Assert (Test-Path $Nothing) 'The folder was deleted.'
    $focus = Get-Focus
    Write-Line "  the focus is on '$($focus ? $focus.Current.Name : 'nothing')'"
    Assert ($focus -and $focus.Current.Name -like 'Gone folder, *') "The focus is on '$($focus ? $focus.Current.Name : 'nothing')'."
    & $title 'Gone folder'
  }
  Step 'the cross takes a folder off the list' {
    Press (Find 'Remove Gone folder from the library' 'Button' $window)
    Wait-Gone 'Gone folder, *' 'ListItem'
    Assert ($Gone -notin (Read-Folders)) 'It is still in the file.'
    Start-Sleep -Milliseconds 500
    $focus = Get-Focus
    Write-Line "  the focus is on '$($focus ? $focus.Current.Name : 'nothing')' after the cross"
    Assert ($focus -and $focus.Current.Name -like 'X:\, *') "The focus is on '$($focus ? $focus.Current.Name : 'nothing')'."
    & $title 'X:\'
    Save-Picture 'after the cross' $window
  }
  Step 'a private session shows the folders and lets none be changed' {
    Switch-Private
    [Desk]::SetForegroundWindow($window) | Out-Null
    Find 'Folders cannot be added or removed in a private session.' 'Text' $window | Out-Null
    Assert (-not (Find 'Add folder…' 'Button' $window).Current.IsEnabled) 'A folder can be added.'
    $before = (Read-Folders) -join '|'
    & $folder 'X:\, *'
    Send-Key 'Del'
    Find 'Folders cannot be removed in a private session.' 'Text' $window | Out-Null
    Save-Picture 'a private session' $window
    Assert (((Read-Folders) -join '|') -eq $before) 'The file has changed.'
    Switch-Private
    [Desk]::SetForegroundWindow($window) | Out-Null
    Wait-For 'Add folder to be enabled' { (Find 'Add folder…' 'Button' $window).Current.IsEnabled } 5 | Out-Null
  }
  $left = (Read-Folders) -join '|'
  Stop-Player
  Step 'the list is the same after a new start' {
    Start-Player
    $window = Open-Library
    Find 'My videos, *4 videos' 'ListItem' $window | Out-Null
    Save-Picture 'after a new start' $window
    Assert (((Read-Folders) -join '|') -eq $left) 'The file has changed.'
    Assert (@(Get-Rows 'FolderList' $window).Count -eq @($left -split '\|').Count) 'Another number of folders is listed.'
  }
  Stop-Player
  subst X: /D
}

# One after the other, to the last one.
Scenario 'library-remove-all' {
  New-Library
  New-Profile -Folders $Mine, $Nothing, $Gone, $Many
  Start-Player
  $window = Open-Library
  $open = { param($Name) $item = Find $Name 'ListItem' $window; $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select(); $item.SetFocus(); Start-Sleep -Milliseconds 500 }
  $title = { param($Name) Wait-For "the folder '$Name'" { (Find-Id 'PageTitle' $window).Current.Name -eq $Name } 5 | Out-Null }
  Step 'the last of the list goes by Del: the one before it is open and has the focus' {
    & $open 'Two thousand, *'
    Send-Key 'Del'
    Wait-Gone 'Two thousand, *' 'ListItem'
    Wait-Focus 'Gone folder, *'
    & $title 'Gone folder'
  }
  Step 'the last of the list goes by its cross: the same' {
    Press (Find 'Remove Gone folder from the library' 'Button' $window)
    Wait-Gone 'Gone folder, *' 'ListItem'
    Wait-Focus 'Empty folder, *'
    & $title 'Empty folder'
    Save-Picture 'after the cross of the last one' $window
  }
  Step 'a folder that is not open goes by its cross: the open one stays open' {
    Press (Find 'Remove My videos from the library' 'Button' $window)
    Wait-Gone 'My videos, *' 'ListItem'
    Wait-Focus 'Empty folder, *'
    & $title 'Empty folder'
  }
  Step 'the only one goes: the focus is on Add folder in the middle' {
    Send-Key 'Del'
    Find 'No folders yet' 'Text' $window | Out-Null
    Start-Sleep -Milliseconds 700
    Save-Picture 'all removed' $window
    $focus = Get-Focus
    Assert ($focus -and $focus.Current.AutomationId -eq 'EmptyAddButton') "The focus is on '$($focus ? $focus.Current.Name : 'nothing')' ($($focus ? $focus.Current.AutomationId : ''))."
    Assert (@(Read-Folders).Count -eq 0) 'The file has folders.'
  }
}

# The buttons above the lists, when Windows shows text twice as large.
Scenario 'large-headers' {
  New-Library
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  try {
    foreach ($size in 200, 100) {
      Set-ItemProperty $access TextScaleFactor $size -Type DWord
      New-Profile -Playlists -Folders $Mine, $Nothing
      Start-Player
      $names = [ordered]@{ Playlists = 'Add YouTube playlist…', 'Save the current queue as a playlist'; Library = @('Add folder…'); Music = @('Music folders') }
      foreach ($name in $names.Keys) {
        Step "text $size %: the buttons above $name" {
          $window = switch ($name) { 'Playlists' { Open-Playlists } 'Library' { Open-Library } 'Music' { [Desk]::SetForegroundWindow($MainWindow) | Out-Null; Press (Find 'Music' 'Button' $MainWindow); Wait-Window 'Music' } }
          try {
            foreach ($width in 980, 760) {
              Set-Size $window $width 700
              Save-Picture "$name, text $size, $width" $window
              $frame = [Desk]::FrameOf($window)
              foreach ($button in $names[$name]) {
                $box = (Find $button 'Button' $window).Current.BoundingRectangle
                Write-Line "  text $size %, ${width}, ${button}: $($box.Width) x $($box.Height)"
                if ($size -eq 200) { Assert ($box.Height -ge 41) "'$button' is $($box.Height) high: its letters touch the border." }
                else { Assert ([Math]::Abs($box.Height - 32) -le 1) "'$button' is $($box.Height) high and was 32." }
                Assert ($box.Right -le $frame.Right -and $box.X -ge $frame.Left -and $box.Width -gt 60) "'$button' is cut off."
              }
              if ($name -eq 'Music') {
                $tab = (Find 'Folders' 'ListItem' $window).Current.BoundingRectangle
                $search = (Find 'Search music' '' $window).Current.BoundingRectangle
                Write-Line "  text $size %, ${width}, the last tab: $($tab.X) to $($tab.Right), the search from $($search.X)"
                Assert ($tab.Width -gt 30 -and $tab.Right -le $search.X) 'The tab Folders is covered.'
              }
            }
          } finally { Close-Window $window }
        }
      }
      Step "text $size %: the kinds of files in Settings" {
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Press (Find 'Settings' 'Button' $MainWindow)
        $window = Wait-Window 'Settings*'
        Select-Page 'Integration' $window
        Set-Size $window 760 900
        Save-Picture "the kinds of files, text $size" $window
        $first, $beside, $below = '.mkv', '.mp4', '.mov' | ForEach-Object { (Find $_ 'CheckBox' $window).Current.BoundingRectangle }
        Write-Line "  text $size %: $($first.Height) high, the next is $($beside.X - $first.X) beside it and $($below.Y - $first.Y) below"
        Assert ($below.Y -ge $first.Bottom) 'The rows overlap.'
        if ($size -eq 100) { Assert ($beside.X - $first.X -eq 116 -and $below.Y - $first.Y -in 34, 36) 'The grid is not as it was: 116 and 34.' }
        else { Assert ($first.Height -ge 36) "A row is $($first.Height) high, less than its text." }
        Close-Window $window
      }
      Stop-Player
    }
  } finally { Remove-ItemProperty $access TextScaleFactor }
}

# The tabs, the search and the list of folders above the music, with the mouse left out.
Scenario 'music-header' {
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  try {
    foreach ($look in @{ Size = 200; Width = 760 }, @{ Size = 100; Width = 980 }) {
      $where = "text $($look.Size) %, $($look.Width)"
      Set-ItemProperty $access TextScaleFactor $look.Size -Type DWord
      New-Profile
      Start-Player
      Press (Find 'Music' 'Button' $MainWindow)
      $window = Wait-Window 'Music'
      Set-Size $window $look.Width 700
      Find 'Evening Tide*' 'ListItem' $window -Seconds 30 | Out-Null
      $tab = { param($name) Find $name 'ListItem' $window }
      $choose = { param($name) (& $tab $name).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select(); Start-Sleep -Milliseconds 500 }

      Step "${where}: nothing in the header covers anything" {
        $frame = [Desk]::FrameOf($window)
        $boxes = [ordered]@{}
        foreach ($name in 'Albums', 'Artists', 'Folders') { $boxes[$name] = (& $tab $name).Current.BoundingRectangle }
        $boxes['Search music'] = (Find 'Search music' '' $window).Current.BoundingRectangle
        $boxes['Music folders'] = (Find 'Music folders' 'Button' $window).Current.BoundingRectangle
        foreach ($name in $boxes.Keys) {
          $box = $boxes[$name]
          Write-Line "  ${name}: $($box.X), $($box.Y), $($box.Width) x $($box.Height)"
          Assert ($box.X -ge $frame.Left -and $box.Right -le $frame.Right) "'$name' is cut off."
          foreach ($other in $boxes.Keys) {
            if ($other -eq $name) { continue }
            $both = [System.Windows.Rect]::Intersect($box, $boxes[$other])
            Assert ($both.IsEmpty -or $both.Width -le 1 -or $both.Height -le 1) "'$name' and '$other' cover each other."
          }
        }
        $rows = $boxes['Music folders'].Y -ge $boxes['Search music'].Bottom ? 2 : 1
        Assert ($rows -eq ($look.Size -eq 200 ? 2 : 1)) "The search and 'Music folders' are in $rows row(s)."
      }
      Step "${where}: each tab lists its own" {
        foreach ($one in @('Artists', 'The Harbor Trio*'), @('Folders', 'Music\Evening Tide*'), @('Albums', 'Evening Tide*')) {
          & $choose $one[0]
          Find $one[1] 'ListItem' $window | Out-Null
          Save-Picture "$where, $($one[0])" $window
        }
      }
      Step "${where}: Tab goes from the tabs to the search, and on to Music folders" {
        (& $tab 'Albums').SetFocus()
        $order = @(foreach ($press in 1..3) { Send-Key 'Tab'; $focus = Get-Focus; $focus ? $focus.Current.Name : '-' })
        Write-Line "  $($order -join ' > ')"
        Assert ($order[0] -eq 'Search music') "After the tabs comes '$($order[0])'."
        Assert ($order[1] -eq 'Music folders') "After the search comes '$($order[1])'."
      }
      Step "${where}: the search filters the list" {
        & $choose 'Albums'
        (& $tab 'Albums').SetFocus()
        Send-Key 'Tab'
        Send-Text 'zzz'
        Wait-Gone 'Evening Tide*' 'ListItem'
        Save-Picture "$where, nothing found" $window
        1..3 | ForEach-Object { Send-Key 'Back' }
        Send-Text 'slow'
        Find 'Evening Tide*' 'ListItem' $window | Out-Null
        Save-Picture "$where, found" $window
        1..4 | ForEach-Object { Send-Key 'Back' }
      }
      Step "${where}: the list of folders opens at its button" {
        $button = Find 'Music folders' 'Button' $window
        $button.SetFocus()
        Send-Key 'Enter'
        $inside = (Find 'Scan again' 'Button').Current.BoundingRectangle
        Start-Sleep -Milliseconds 400
        Save-Picture "$where, Music folders" $window
        $box = $button.Current.BoundingRectangle
        Write-Line "  the button: $($box.X) to $($box.Right), down to $($box.Bottom); Scan again: $($inside.X) to $($inside.Right), from $($inside.Y)"
        Assert ($inside.Y -ge $box.Bottom -and $inside.Y - $box.Bottom -lt 340) 'The list is not right below its button.'
        Assert ($inside.X -lt $box.Right -and $inside.X -gt $box.Right - 380) 'The list is not at its button.'
        Send-Key 'Esc'
        Wait-Gone 'Scan again' 'Button'
        Wait-Focus 'Music folders'
      }
      Close-Window $window
      Stop-Player
    }
  } finally { Remove-ItemProperty $access TextScaleFactor }
}

Scenario 'library-many' {
  New-Library
  New-Profile -Folders $Many, $Mine
  Start-Player
  $window = Open-Library
  Step 'two thousand videos are listed' {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Find 'Two thousand, 2000 videos' 'ListItem' $window -Seconds 30 | Out-Null
    Write-Line "  after $($watch.Elapsed.TotalSeconds) s"
    Find 'Video 1.mkv, video' 'ListItem' $window | Out-Null
    Save-Picture 'two thousand' $window
  }
  Step 'End and Home go through all of them' {
    (Find 'Video 1.mkv, video' 'ListItem' $window).SetFocus()
    Send-Key 'End'
    Wait-Focus 'Video 2000.mkv, video'
    Save-Picture 'the end of the list' $window
    Send-Key 'Home'
    Wait-Focus 'Video 1.mkv, video'
  }
  Step 'the chosen video and the focus stay while the folder is read again' {
    Send-Key 'End'
    Wait-Focus 'Video 2000.mkv, video'
    foreach ($press in 1..3) {
      Send-Key 'F5'
      Send-Key 'Up'
      Start-Sleep -Milliseconds 300
    }
    Wait-Focus 'Video 1997.mkv, video'
    Start-Sleep -Seconds 2
    Wait-Focus 'Video 1997.mkv, video'
    Assert ((Get-Focus).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Current.IsSelected) 'It is not chosen any more.'
    Assert (-not (Get-Focus).Current.IsOffscreen) 'It is out of sight.'
    Save-Picture 'after reading again' $window
  }
}

Scenario 'library-look' {
  New-Library
  $personal = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  foreach ($case in @('Light', 1, 100), @('Dark', 1, 100), @('Light', 1, 200)) {
    $theme, $light, $size = $case
    $how = "$theme, text $size %"
    Set-ItemProperty $personal AppsUseLightTheme $light -Type DWord
    Set-ItemProperty $access TextScaleFactor $size -Type DWord
    New-Profile -Theme $theme -Folders $Mine, $Nothing, $Gone
    Start-Player
    $window = Open-Library
    Step "${how}: the window, wide and narrow" {
      Find 'My videos, *4 videos' 'ListItem' $window | Out-Null
      Save-Picture $how $window
      Assert-Caption 'Library' $window
      foreach ($width in 980, 760) {
        Set-Size $window $width 700
        Save-Picture "$how, $width" $window
        $frame = [Desk]::FrameOf($window)
        $boxes = foreach ($name in 'Search videos in all folders', 'Refresh', 'Add folder…') { (Find $name '' $window).Current.BoundingRectangle }
        Write-Line "  ${how}, ${width}: $(($boxes | ForEach-Object { "$($_.X),$($_.Y) $($_.Width)x$($_.Height)" }) -join ' | ')"
        foreach ($box in $boxes) { Assert ($box.X -ge $frame.Left -and $box.Right -le $frame.Right) "$box is cut off." }
        if ($size -eq 100) { Assert (($boxes.Y | Measure-Object -Maximum -Minimum | ForEach-Object { $_.Maximum - $_.Minimum }) -le 4) 'The header has more than one row.' }
        else { Assert ($boxes[2].Height -ge 34 -and $boxes[2].Width -gt 100) "'Add folder…' is $($boxes[2].Width) x $($boxes[2].Height)." }
      }
    }
    Stop-Player
  }
  Remove-ItemProperty $access TextScaleFactor
}

# The sign-in of YouTube. Nothing is typed into its page: there is no account.
$Accounts = Join-Path $LocalData 'youtube-signin-profiles'

function Open-YouTubeSettings {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  $window = Get-AppWindows | Where-Object { [Desk]::TitleOf($_) -like 'Settings*' } | Select-Object -First 1
  if (-not $window) { Press (Find 'Settings' 'Button' $MainWindow); $window = Wait-Window 'Settings*' }
  [Desk]::SetForegroundWindow($window) | Out-Null
  Select-Page 'Integration' $window
  $window
}

# UI Automation gets nothing of a page in WebView2 here. The page is there when the message that covers it is gone and
# the blue button of Google is painted below the text of the player.
function Wait-SignInPage([IntPtr]$Window) {
  Wait-For 'the page of Google' {
    if (Test-Shown 'The sign-in window could not open' 'Text' $Window) { throw 'It says that it could not open.' }
    $text = (Find-Id 'About' $Window).Current.BoundingRectangle
    $frame = [Desk]::FrameOf($Window)
    $page = [System.Windows.Rect]::new($frame.Left + 10, $text.Bottom + 12, $frame.Right - $frame.Left - 20, $frame.Bottom - $text.Bottom - 22)
    -not (Test-Shown 'Opening the sign-in…' 'Text' $Window) -and (Get-Look $page).Coloured -gt 500
  } 45 | Out-Null
  Start-Sleep -Seconds 1
}

function Show-Element($Element) {
  $Element.GetCurrentPattern([System.Windows.Automation.ScrollItemPattern]::Pattern).ScrollIntoView()
  Start-Sleep -Milliseconds 700
}

function Get-ProfileCount { @(Get-ChildItem $Accounts -Directory -ErrorAction Ignore).Count }

$NoGoogle = 'It opens the sign-in page of Google. Pass -GoogleSignIn for it.'
Scenario 'youtube-sign-in' {
  if (-not $GoogleSignIn) { Skip 'the sign-in window of YouTube' $NoGoogle; return }
  New-Profile
  Start-Player
  $settings = Open-YouTubeSettings
  Step 'Settings has the section, and says that nobody is signed in' {
    Find 'YOUTUBE' 'Text' $settings | Out-Null
    Find 'Not signed in.' 'Text' $settings | Out-Null
    $button = Find-Id 'YouTubeSignInButton' $settings
    Show-Element $button
    Save-Picture 'the section' $settings
    Assert ($button.Current.IsEnabled) 'The button cannot be pressed.'
    Assert (-not (Test-Shown 'Remove sign-in files' 'Button' $settings)) 'There are files of a sign-in.'
  }
  $open = {
    [Desk]::SetForegroundWindow($settings) | Out-Null
    Press (Find-Id 'YouTubeSignInButton' $settings)
    Wait-Window 'Sign in to YouTube'
  }
  Step 'the button opens a window with the page of Google' {
    $script:SignIn = & $open
    Wait-SignInPage $SignIn
    Save-Picture 'the sign-in' $SignIn
    Save-Tree 'the sign-in'
    Assert (-not (Test-Shown 'The sign-in window could not open' 'Text' $SignIn)) 'It did not open.'
  }
  Step 'there is one profile while it is open, and no saved account' {
    Assert ((Get-ProfileCount) -eq 1) "There are $(Get-ProfileCount) profiles."
    Assert (-not (Test-Path (Join-Path $LocalData 'youtube-account.bin'))) 'An account was saved.'
  }
  Step 'Settings says only that nobody is signed in while the window is open' {
    foreach ($look in 'as it is', 'in front again') {
      if ($look -ne 'as it is') { [Desk]::SetForegroundWindow($settings) | Out-Null; Start-Sleep -Seconds 2 }
      $state = (Find-Id 'YouTubeAccountStatus' $settings).Current.Name
      Write-Line "  ${look}: '$state'"
      Assert ($state -eq 'Not signed in.') "It says '$state'."
      Assert (-not (Test-Shown 'Remove sign-in files' 'Button' $settings)) 'It offers to remove files.'
    }
    Save-Picture 'Settings while the window is open' $settings
  }
  Step 'the button does not open a second one' {
    $again = & $open
    Assert ($again -eq $SignIn) 'It is another window.'
    Assert ((Get-ProfileCount) -eq 1) "There are $(Get-ProfileCount) profiles."
  }
  Step 'the window in a size of 760 x 700' { Set-Size $SignIn 760 700; Start-Sleep -Seconds 1; Save-Picture 'the sign-in 760x700' $SignIn }
  Step 'the profile is gone within 10 s of closing it, and nothing is said to be left' {
    Close-Window $SignIn
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Wait-For 'the profile to be gone' { (Get-ProfileCount) -eq 0 } 10 | Out-Null
    Write-Line "  after $($watch.Elapsed.TotalSeconds) s"
    Assert (-not (Test-Path (Join-Path $LocalData 'youtube-account.bin'))) 'An account was saved.'
    [Desk]::SetForegroundWindow($settings) | Out-Null
    Start-Sleep -Seconds 3
    $state = (Find-Id 'YouTubeAccountStatus' $settings).Current.Name
    Assert ($state -eq 'Not signed in.') "Settings says '$state'."
    Assert (-not (Test-Shown 'Remove sign-in files' 'Button' $settings)) 'It offers to remove files.'
    Save-Picture 'Settings after the window' $settings
  }
  Step 'a private session closes the window' {
    $script:SignIn = & $open
    Wait-For 'the profile' { (Get-ProfileCount) -eq 1 } 15 | Out-Null
    Start-Sleep -Seconds 3
    Switch-Private
    Wait-For 'the window to close' { $SignIn -notin (Get-AppWindows) } 5 | Out-Null
    Wait-For 'the profile to be gone' { (Get-ProfileCount) -eq 0 } 10 | Out-Null
  }
  Step 'nobody can sign in during a private session' {
    $settings = Open-YouTubeSettings
    Find 'Private session: a YouTube sign-in is not used. To sign in, turn Private session off first.' 'Text' $settings | Out-Null
    Assert (-not (Find-Id 'YouTubeSignInButton' $settings).Current.IsEnabled) 'The button can be pressed.'
    Show-Element (Find-Id 'YouTubeSignInButton' $settings)
    Save-Picture 'a private session' $settings
  }
  Step 'and again after it' {
    Switch-Private
    $settings = Open-YouTubeSettings
    Wait-For 'the button' { (Find-Id 'YouTubeSignInButton' $settings).Current.IsEnabled } 5 | Out-Null
  }
  Step 'the journal of the player has nothing of the page' {
    $told = (Read-Logs) -split "`n" | Where-Object { $_ -match 'google|https?://|accounts\.|ServiceLogin|cookie=|SAPISID' }
    (Read-Logs) -split "`n" | Where-Object { $_ -match 'youtube' } | ForEach-Object { Write-Line "  LOG $_" }
    Assert (-not $told) "It has: $(($told | Select-Object -First 3) -join ' / ')"
  }
}

Scenario 'youtube-sign-in-look' {
  if (-not $GoogleSignIn) { Skip 'the look of the sign-in window' $NoGoogle; return }
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  foreach ($case in @('Dark', 100), @('Light', 200)) {
    $theme, $size = $case
    Set-ItemProperty $access TextScaleFactor $size -Type DWord
    New-Profile -Theme $theme
    Start-Player
    Step "$theme, text $size %: the section and the window" {
      $settings = Open-YouTubeSettings
      Set-Size $settings 760 700
      Show-Element (Find-Id 'YouTubeSignInButton' $settings)
      Save-Picture "$theme $size, the section" $settings
      $box = (Find-Id 'YouTubeSignInButton' $settings).Current.BoundingRectangle
      $frame = [Desk]::FrameOf($settings)
      Assert ($box.X -ge $frame.Left -and $box.Right -le $frame.Right) 'The button is cut off.'
      Press (Find-Id 'YouTubeSignInButton' $settings)
      $window = Wait-Window 'Sign in to YouTube'
      Wait-SignInPage $window
      $about = Find-Id 'About' $window
      $text = $about.Current.BoundingRectangle
      $all = [Desk]::FrameOf($window)
      $page = $all.Bottom - $text.Bottom - 10
      Write-Line "  $theme, text $size %: the text is $($text.Height) high, the page has $page of $($all.Bottom - $all.Top)"
      Assert ($text.Height -le 152.5) "The text is $($text.Height) high."
      Assert ($page * 2 -gt $all.Bottom - $all.Top) 'The page has less than half of the window.'
      $scroll = { $about.GetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern).Current }
      $pattern = $null # a text that fits may have none
      $moves = $about.TryGetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern, [ref]$pattern) -and (& $scroll).VerticallyScrollable
      # Nothing but Tab goes to the page of Google.
      $reached = $false
      foreach ($press in 1..25) { Send-Key 'Tab'; $focus = Get-Focus; if ($focus -and $focus.Current.Name -eq 'About this sign-in') { $reached = $true; break } }
      Write-Line "  $theme, text $size %: it scrolls: $moves, Tab reaches it: $reached"
      Assert ($moves -eq ($size -eq 200)) "It scrolls: $moves."
      Assert ($reached -eq ($size -eq 200)) "Tab reaches it: $reached."
      if ($reached) {
        foreach ($press in 1..6) { Send-Key 'Down' }
        Start-Sleep -Milliseconds 500
        Write-Line "  after Down it stands at $([int](& $scroll).VerticalScrollPercent) %"
        Save-Picture "$theme $size, the text moved" $window
        Assert ((& $scroll).VerticalScrollPercent -gt 0) 'Down does not move it.'
      }
      Save-Picture "$theme $size, the sign-in" $window
      Assert-Caption 'Sign in to YouTube' $window
      Set-Size $window 760 700
      Start-Sleep -Milliseconds 700
      Save-Picture "$theme $size, the sign-in 760x700" $window
      Close-Window $window
    }
    Stop-Player
  }
  Remove-ItemProperty $access TextScaleFactor
}

# The questions of the player: the theme of the player, whatever Windows has, and the default button in its accent.
Scenario 'questions' {
  $personal = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'
  $accent = '2563eb' # of the palette the player starts with, in both themes
  foreach ($pair in @('Dark', 1, 'light'), @('Light', 0, 'dark'), @('Light', 1, 'light')) {
    $theme, $light, $windows = $pair
    Set-ItemProperty $personal AppsUseLightTheme $light -Type DWord
    New-Profile -Theme $theme -Playlists
    Start-Player
    $look = {
      param([string]$What, [string]$Button, [IntPtr]$Window)
      Start-Sleep -Milliseconds 700
      Save-Picture "$theme on $windows, $What" $Window
      $element = Find-Id $Button $Window
      $color = (Get-Contrast $element 6).Ground.Name.Substring(2)
      $box = $element.Current.BoundingRectangle
      # Below the buttons there is nothing but the question itself.
      $ground = (Get-Look ([System.Windows.Rect]::new($box.X, $box.Bottom + 8, 60, 8))).Strongest
      $shade = Get-Luminance ([System.Drawing.ColorTranslator]::FromHtml("#$ground"))
      Write-Line "  $theme on $windows, ${What}: the default button is $color, the question $ground"
      Send-Key 'Esc'
      Assert (($shade -lt 0.2) -eq ($theme -eq 'Dark')) "The question is not ${theme}: $ground."
      Assert ($color -eq $accent) "The default button is $color and not $accent."
    }
    Step "$theme on ${windows}: Open URL" {
      Press (Find 'Open URL' 'Button' $MainWindow)
      (Find '' 'Edit' $MainWindow).GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue('https://example.invalid/film')
      & $look 'Open URL' 'PrimaryButton' $MainWindow
    }
    Step "$theme on ${windows}: the link of History can be read" {
      Press (Find 'History' 'Button' $MainWindow)
      Start-Sleep -Milliseconds 700
      $element = Find 'kept forever' 'Hyperlink' $MainWindow
      $link = Get-Contrast $element 1
      $box = $element.Current.BoundingRectangle
      $before = (Find 'Everything*opened*' 'Text' $MainWindow).Current.BoundingRectangle
      Write-Line "  the text is at $($before.Y), $($before.Height) high, and the link at $($box.Y), $($box.Height) high, $($box.X - $before.Right) after it"
      Assert ([Math]::Abs(($before.Y + $before.Bottom) - ($box.Y + $box.Bottom)) -le 3) 'The link is not on the line of the text.'
      Save-Picture "$theme on $windows, History"
      Write-Line ('  {0} on {1}, the link: {2:n1} ({3} on {4})' -f $theme, $windows, $link.Ratio, $link.Text.Name, $link.Ground.Name)
      Assert ($link.Ratio -ge 4.5) ('Its contrast is {0:n1}: {1} on {2}.' -f $link.Ratio, $link.Text.Name, $link.Ground.Name)
    }
    Step "$theme on ${windows}: Move to Trash" {
      $more = Find "More, $($Films[1])" 'Button'; $more.SetFocus(); Press $more
      Press (Find 'Move to Trash…' 'MenuItem')
      Wait-Focus 'Cancel'
      $button = Get-Focus
      & $look 'Move to Trash' 'CloseButton' $MainWindow
    }
    Step "$theme on ${windows}: Rename a playlist" {
      Press (Find 'Home' 'Button' $MainWindow)
      $window = Open-Playlists
      Select-Playlist 'Friday films' $window
      Press (Find 'Playlist options' 'Button' $window)
      Press (Find 'Rename…' 'MenuItem')
      Wait-Focus 'Playlist name'
      try { & $look 'Rename' 'PrimaryButton' $window } finally { Close-Window $window }
    }
    Step "$theme on ${windows}: Clear watch history" {
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Press (Find 'Settings' 'Button' $MainWindow)
      $window = Wait-Window 'Settings*'
      Select-Page 'Integration' $window
      Press (Wait-For 'the button to clear the history' { Find-All 'Clear watch history*' 'Button' $window | Select-Object -First 1 })
      Wait-Focus 'Cancel'
      try { & $look 'Clear watch history' 'CloseButton' $window } finally { Close-Window $window }
    }
    Stop-Player
  }
  Set-ItemProperty $personal AppsUseLightTheme 1 -Type DWord
}

function Open-Other([string]$Name) {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Press (Find $Name 'Button' $MainWindow)
  Wait-Window $Name
}

# Windows writes selected text in white, whatever is behind it.
Scenario 'selected-text' {
  $cases = [ordered]@{
    'Scope' = @{ theme = 'Dark'; palette = 'Scope'; dark_palette = 'Scope' }
    'the accent of Windows, dark' = @{ theme = 'Dark'; accent_source = 'System' }
    'the own accent, dark' = @{ theme = 'Dark' }
    'the own accent, light' = @{ theme = 'Light' }
  }
  foreach ($how in $cases.Keys) {
    New-Profile -Playlists -Look $cases[$how]
    Start-Player
    $see = {
      param($Box, [IntPtr]$Window, [string]$What)
      Start-Sleep -Milliseconds 500
      $range = $Box.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern).GetSelection()[0]
      $chosen = $range.GetText(-1)
      $parts = @($range.GetBoundingRectangles())
      Assert ($chosen -and $parts.Count) 'Nothing is selected.'
      $look = Get-Contrast ([pscustomobject]@{ Current = [pscustomobject]@{ BoundingRectangle = $parts[0] } }) 1
      Save-Picture "$how, $What" $Window
      Write-Line ("  ${how}, ${What}: '$chosen' {0:n1} ({1} on {2})" -f $look.Ratio, $look.Text.Name, $look.Ground.Name)
      Assert ($look.Ratio -ge 4.5) ('The contrast is {0:n1}: {1} on {2}.' -f $look.Ratio, $look.Text.Name, $look.Ground.Name)
    }
    Step "${how}: the name in Rename" {
      $window = Open-Playlists
      Select-Playlist 'Friday films' $window
      Press (Find 'Playlist options' 'Button' $window)
      Press (Find 'Rename…' 'MenuItem')
      Wait-Focus 'Playlist name'
      try { & $see (Get-Focus) $window 'Rename' } finally { Send-Key 'Esc'; Close-Window $window }
    }
    Step "${how}: the search of History" {
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Press (Find 'History' 'Button' $MainWindow)
      Set-Search 'long way north'
      $box = Find-Id 'SearchBox' $MainWindow
      $box.SetFocus()
      Send-Key 'Ctrl+A'
      & $see $box $MainWindow 'the search of History'
    }
    Stop-Player
  }
}

# The page without a history, as wide as ever, and whole when Windows shows larger text.
Scenario 'first-run-text' {
  $access = 'HKCU:\Software\Microsoft\Accessibility'
  if (-not (Test-Path $access)) { New-Item $access | Out-Null }
  try {
    foreach ($size in 100, 200) {
      Set-ItemProperty $access TextScaleFactor $size -Type DWord
      New-Profile -NoHistory
      Start-Player
      foreach ($width in 1440, 760) {
        Step "the buttons with text at $size %, in a window $width wide" {
          Set-Size $MainWindow $width 760
          Save-Picture "first run $size $width"
          $frame = [Desk]::FrameOf($MainWindow)
          $boxes = [ordered]@{}
          foreach ($name in 'Open file', 'Open URL', 'Music', 'Jellyfin', 'YouTube') {
            $button = Find $name 'Button' $MainWindow
            $box = $boxes[$name] = $button.Current.BoundingRectangle
            $texts = @($button.FindAll($Descendants, [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::Text)) | ForEach-Object { $_.Current.BoundingRectangle })
            Write-Line "  $size %, ${width}: $name is $($box.Width) x $($box.Height), its texts $(($texts | ForEach-Object { "$($_.Width) x $($_.Height)" }) -join ', ')"
            Assert $texts.Count "'$name' shows no text."
            foreach ($text in $texts) { Assert ($text.X -ge $box.X + 4 -and $text.Right -le $box.Right - 4 -and $text.Y -ge $box.Y -and $text.Bottom -le $box.Bottom) "The text of '$name' ($text) does not fit in $box." }
            Assert ($box.X -ge $frame.Left -and $box.Right -le $frame.Right) "'$name' leaves the window."
          }
          $row = $boxes['Music'].Right - $boxes['Open URL'].X
          if ($size -eq 100) { Assert ([Math]::Abs($row - 280) -le 1 -and [Math]::Abs($boxes['Open file'].Width - 280) -le 1) "The widths are $($boxes['Open file'].Width) and $row, not 280." }
        }
      }
      Stop-Player
    }
  } finally { Remove-ItemProperty $access TextScaleFactor }
}

# The main buttons stay in the accent under the mouse.
Scenario 'hover' {
  foreach ($theme in 'Light', 'Dark') {
    New-Profile -Theme $theme -Playlists
    Start-Player
    $try = {
      param($Element, [IntPtr]$Window, [string]$What)
      [Desk]::Move(12, 1000)
      Start-Sleep -Milliseconds 800 # a question fades in, after it has the focus
      $rest = (Get-Contrast $Element).Ground
      $box = $Element.Current.BoundingRectangle
      [Desk]::Move([int]($box.X + 12), [int]($box.Y + $box.Height / 2))
      Start-Sleep -Milliseconds 600
      $over = Get-Contrast $Element
      $now = $over.Ground
      Save-Picture "$theme, $What under the mouse" $Window
      Write-Line "  $theme, ${What}: $($rest.Name) and under the mouse $($now.Name)"
      [Desk]::Mouse(0x2)
      Start-Sleep -Milliseconds 400
      $down = Get-Contrast $Element
      Save-Picture "$theme, $What pressed" $Window
      [Desk]::Move(12, 1000) # let go beside it, so that nothing happens
      [Desk]::Mouse(0x4)
      Write-Line ("  $theme, ${What}: pressed {0}, its text {1} ({2:n1})" -f $down.Ground.Name, $down.Text.Name, $down.Ratio)
      Assert ($down.Ground.B - $down.Ground.R -gt 70 -and $down.Text.B -gt 180) "Pressed it is $($down.Ground.Name) with $($down.Text.Name)."
      Assert ($over.Ratio -ge 4.5) "The text under the mouse is $($over.Text.Name) on $($over.Ground.Name)."
      Assert ($now.Name -ne $rest.Name) 'Nothing has changed: the mouse was not over it.'
      Assert ([Math]::Max($now.R, [Math]::Max($now.G, $now.B)) - [Math]::Min($now.R, [Math]::Min($now.G, $now.B)) -gt 70) "It turns from $($rest.Name) to $($now.Name)."
    }
    Step "${theme}: Resume on Home" { & $try (Find "Resume, $($Films[0])" 'Button') $MainWindow 'Resume' }
    Step "${theme}: Open file on Home" { Set-Size $MainWindow 1440 960; & $try (Find 'Open file' 'Button') $MainWindow 'Open file' }
    Step "${theme}: Play in Playlists" {
      $window = Open-Playlists
      Select-Playlist 'Friday films' $window
      try { & $try (Find 'Play this playlist' 'Button' $window) $window 'Play' } finally { Close-Window $window }
    }
    Step "${theme}: the default button of a question" {
      $window = Open-Playlists
      Select-Playlist 'Friday films' $window
      Press (Find 'Playlist options' 'Button' $window)
      Press (Find 'Remove…' 'MenuItem')
      Wait-Focus 'Cancel'
      try { & $try (Find-Id 'CloseButton' $window) $window 'Cancel' } finally { Send-Key 'Esc'; Close-Window $window }
    }
    Stop-Player
  }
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
    Step 'high contrast: the chosen segment has the colour Windows selects with' {
      $color = [Desk]::GetSysColor(13)
      $wanted = '{0:x2}{1:x2}{2:x2}' -f ($color -band 255), ($color -shr 8 -band 255), ($color -shr 16 -band 255)
      Select-Page 'Playback' $window
      $on = (Get-Contrast (Find-Id 'Speed100' $window)).Ground.Name.Substring(2)
      $off = (Get-Contrast (Find-Id 'Speed200' $window)).Ground.Name.Substring(2)
      Write-Line "  chosen $on, not chosen $off, Windows $wanted"
      Assert ($on -eq $wanted -and $off -ne $on) "The chosen one is $on, the others are $off, Windows selects with $wanted."
    }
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
      $names = { @('AccentSystemBtn', 'AccentBrandBtn' | ForEach-Object { $b = (Find-Id $_ $window).Current; "$($b.Name) [$($b.ItemStatus)]" }) -join ', ' }
      $first = & $names
      Press (Find 'System accent' 'Button' $window)
      Start-Sleep -Milliseconds 700
      Write-Line "  before: $first; after: $(& $names)"
      Assert ($first -match '^System accent \[\], .+ \[Selected\]$' -and (& $names) -match '^System accent \[Selected\], .+ \[\]$') "The buttons are called '$first' and then '$(& $names)'."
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

# The bar of a queue that was left in a Jellyfin title. It comes with the engine, so a machine without one never shows it.
$Waits = 'You stopped in a Jellyfin title'
function Save-WaitingQueue {
  @{ version = 3; index = 1; position = 2460.0; playback = @{ repeat = 'off'; auto_advance = $true; order = @() }
    paths = @((Get-FilmPath $Films[2]), @{ jellyfin = @{ profile = 'a' * 64; item = [guid]::NewGuid(); edition = 'e1' } }, (Get-FilmPath $Films[4])) } |
    ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'queue-resume-jellyfin.json')
}

# What is written in the bar, and its buttons. Its border is 6 wider.
function Get-WaitingBar {
  $bar = Get-Box 'Retry' 'Button' $MainWindow
  foreach ($box in (Get-Box $Waits 'Text' $MainWindow), (Find-Id 'WaitingReason' $MainWindow).Current.BoundingRectangle) { $bar = [System.Windows.Rect]::Union($bar, $box) }
  $bar
}

Scenario 'waiting-title' {
  $silent = [FakeServer]::new()
  $silent.Silent = $true
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Save-WaitingQueue
      $answers = $look.Width -eq 1280 # else a sign-in is saved, and its server says nothing
      if (-not $answers) { Save-JellyfinSignIn $silent.Port }
      Start-Player
      $engine = Get-Engine
      if ($engine -ne 'ready' -and -not (Test-Shown $Waits 'Text' $MainWindow)) {
        Start-Sleep -Seconds 3
        if (-not (Test-Shown $Waits 'Text' $MainWindow)) { Skip 'the bar of a Jellyfin title that waits' $engine; return }
      }
      Set-Size $MainWindow $look.Width $look.Height
      Step "${where}: the bar is there and says why it waits" {
        Find $Waits 'Text' $MainWindow | Out-Null
        $reason = (Find-Id 'WaitingReason' $MainWindow).Current.Name
        Write-Line "  '$reason', at $((Find-Id 'WaitingTime' $MainWindow).Current.Name)"
        Save-Picture "$where, waits" $MainWindow
        Assert ($reason -eq ($answers ? 'Sign in to Jellyfin to go on where you stopped.' : "Connecting to Jellyfin$([char]0x2026)")) "It says '$reason'."
      }
      Step "${where}: Up Next and Retry by keyboard, while the window answers" {
        $button = Find-Id 'WaitingUpNextButton' $MainWindow
        $open = { Test-Shown 'Search Up Next' 'Edit' $MainWindow }
        $before = & $open
        Assert (-not $before) 'Up Next has opened by itself.'
        $button.SetFocus(); Send-Key 'Enter'; Start-Sleep -Milliseconds 700
        Save-Picture "$where, Up Next pressed" $MainWindow
        Assert (& $open) 'Up Next has not opened.'
        Assert (-not (Test-Shown 'NOW PLAYING' 'Text' $MainWindow)) 'It says that something plays.'
        $rows = @(Find-All 'Queue actions' 'Button' $MainWindow).Count
        Assert ($rows -eq 3) "Up Next shows $rows of its 3 rows."
        $panel = Get-Box 'Save .m3u' 'Button' $MainWindow; $bar = Get-WaitingBar
        Write-Line "  Up Next ends at about $($panel.Bottom), the bar begins at $($bar.Top)"
        Assert ($panel.Bottom -le $bar.Top) 'Up Next covers the bar.'
        if (& $open) { (Find-Id 'WaitingUpNextButton' $MainWindow).SetFocus(); Send-Key 'Enter'; Start-Sleep -Milliseconds 700 }
        $watch = [Diagnostics.Stopwatch]::StartNew()
        (Find 'Retry' 'Button' $MainWindow).SetFocus(); Send-Key 'Enter'
        Find $Waits 'Text' $MainWindow | Out-Null
        Write-Line "  after Retry the window answered in $($watch.ElapsedMilliseconds) ms"
        Assert ($watch.ElapsedMilliseconds -lt 2500) 'The window waited.'
      }
      if (-not $answers) {
        Step "${where}: a server that does not answer is named" {
          Wait-For 'another reason' { (Find-Id 'WaitingReason' $MainWindow).Current.Name -notlike 'Connecting*' } 30 | Out-Null
          Write-Line "  '$((Find-Id 'WaitingReason' $MainWindow).Current.Name)'"
          Save-Picture "$where, no answer" $MainWindow
        }
      }
      Step "${where}: the bar does not cover the end of Home" {
        Move-HomeToEnd
        Save-Picture "$where, the end of Home" $MainWindow
        $bar = Get-WaitingBar
        $music = Find-All 'Return to Now Playing*' 'Button' $MainWindow | Select-Object -First 1
        if ($music) { $bar = [System.Windows.Rect]::Union($bar, $music.Current.BoundingRectangle) }
        Write-Line "  the bars: $bar"
        foreach ($name in 'Open file', 'Open URL') { Assert-Apart $name (Get-Box $name 'Button' $MainWindow) $bar }
      }
      Step "${where}: Play Next goes into the queue that waits" {
        $card = Find "$($Films[1])*" 'Button' $MainWindow
        $card.SetFocus(); Send-Key 'Menu'
        Press (Find 'Play Next' 'MenuItem')
        Find "$([char]0x201C)$($Films[1])$([char]0x201D) plays next." 'Text' $MainWindow | Out-Null
        Save-Picture "$where, Play Next" $MainWindow
      }
      Step "${where}: the bar does not cover the end of History" {
        Press (Find 'History' 'Button' $MainWindow)
        Press (Find 'Show as list' 'Button' $MainWindow)
        Start-Sleep -Milliseconds 700
        $scroll = (Find-Id 'Scroll' $MainWindow).GetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern)
        foreach ($turn in 1..2) { $scroll.SetScrollPercent([System.Windows.Automation.ScrollPattern]::NoScroll, 100); Start-Sleep -Milliseconds 500 } # the last rows may be made only now
        $last = Find 'More, Moved Away' 'Button' $MainWindow
        Save-Picture "$where, the end of History" $MainWindow
        $row = $last.Current.BoundingRectangle; $bar = Get-WaitingBar
        Assert (-not $row.IsEmpty) 'The last row is out of sight.'
        $music = Find-All 'Return to Now Playing*' 'Button' $MainWindow | Select-Object -First 1
        if ($music) { $bar = [System.Windows.Rect]::Union($bar, $music.Current.BoundingRectangle) }
        Assert ($row.Bottom -le $bar.Top) "The last row ends at $($row.Bottom), below the top of the bar at $($bar.Top)."
      }
      Stop-Player
      Step "${where}: the queue is kept for the next start" {
        $kept = Get-Content (Join-Path $Profiles 'queue-resume-jellyfin.json') -Raw | ConvertFrom-Json
        Write-Line "  $($kept.paths.Count) entries, at $($kept.position)"
        Assert ($kept.paths.Count -eq 4 -and $kept.position -eq 2460) 'It has changed.'
      }
    }
  } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; $silent.Dispose() }
}

# "Continue on Jellyfin" while the server is silent or gone.
Scenario 'jellyfin-shelf' {
  $silent = [FakeServer]::new()
  $silent.Silent = $true
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Save-JellyfinSignIn $silent.Port
      Start-Player
      Set-Size $MainWindow $look.Width $look.Height
      Close-Notice
      Move-HomeToEnd
      $script:Asking = $null
      $places = {
        $rows = [ordered]@{}
        foreach ($name in 'Continue on Jellyfin') { $rows[$name] = (Get-Box $name 'Text' $MainWindow) }
        foreach ($name in 'Open file', 'Open URL') { $rows[$name] = (Get-Box $name 'Button' $MainWindow) }
        $rows
      }
      Step "${where}: the row has its place while the server is asked" {
        Find 'Continue on Jellyfin' 'Text' $MainWindow | Out-Null
        $message = (Find-Id 'JellyfinShelfMessage' $MainWindow).Current.Name
        Assert ($message -eq "Asking Jellyfin$([char]0x2026)") "It says '$message'."
        $script:Asking = & $places
        Save-Picture "$where, asking" $MainWindow
      }
      Step "${where}: a screen reader hears nothing of the card that holds the place" {
        Assert (-not (Test-Shown 'A' '' $MainWindow)) "There is an element 'A'."
      }
      Step "${where}: the reason is in the row, and nothing has moved" {
        Wait-For 'the reason' { (Find-Id 'JellyfinShelfMessage' $MainWindow).Current.Name -notlike 'Asking*' } 30 | Out-Null
        $message = (Find-Id 'JellyfinShelfMessage' $MainWindow).Current
        $now = & $places
        Write-Line "  '$($message.Name)', $($message.BoundingRectangle)"
        Save-Picture "$where, no answer" $MainWindow
        Assert ($message.Name -like 'Could not reach Jellyfin.*') "It says '$($message.Name)'."
        foreach ($name in $now.Keys) { Assert (-not $now[$name].IsEmpty -and [Math]::Abs($now[$name].Y - $Asking[$name].Y) -lt 1) "'$name' went from $($Asking[$name].Y) to $($now[$name].Y)." }
        Assert-Apart 'The button below' $message.BoundingRectangle $now['Open file']
      }
      Step "${where}: the end of Home can be reached" {
        Move-HomeToEnd
        Save-Picture "$where, the end of Home" $MainWindow
        Assert (-not (Find 'Open URL' 'Button' $MainWindow).Current.IsOffscreen) 'Open URL is out of sight.'
      }
      Stop-Player
    }
    Step 'a computer without a sign-in has no row' {
      Set-TextSize 100
      New-Profile
      Start-Player
      Assert (-not (Test-Shown 'Continue on Jellyfin' 'Text' $MainWindow)) 'There is a row.'
      Stop-Player
    }
  } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; $silent.Dispose() }
}

# The same row with films, and the libraries of a server, music too.
Scenario 'jellyfin-server' {
  $server = New-JellyfinServer
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Start-Player
      $window = [IntPtr]::Zero
      Step "${where}: the libraries of the server" {
        $script:JellyfinBrowser = Open-JellyfinSignedIn $server
        Set-Size $JellyfinBrowser ($look.Width -eq 760 ? 760 : 980) 700
        Find 'Records*' 'ListItem' $JellyfinBrowser | Out-Null
        Find 'Northern Harbour*' 'ListItem' $JellyfinBrowser -Seconds 15 | Out-Null
        Start-Sleep -Milliseconds 800 # the posters
        Save-Picture "$where, the libraries" $JellyfinBrowser
        $search = (Find-Id 'SearchBox' $JellyfinBrowser).Current.BoundingRectangle
        Write-Line "  the search box is $($search.Width) wide"
        Assert ($search.Width -ge ($look.Size -eq 200 ? 300 : 240)) 'The words in the search box are cut off.'
      }
      $window = $JellyfinBrowser
      Step "${where}: the albums of a music library" {
        $row = Find 'Records*' 'ListItem' $window
        $row.SetFocus(); Send-Key 'Enter'
        Find 'Evening Tide, The Harbor Trio*2019' 'ListItem' $window | Out-Null
        Start-Sleep -Milliseconds 800
        Save-Picture "$where, albums" $window
      }
      Step "${where}: the songs of an album" {
        $row = Find 'Evening Tide*' 'ListItem' $window
        $row.SetFocus(); Send-Key 'Enter'
        Find 'Slow Water, The Harbor Trio*4:01' 'ListItem' $window | Out-Null
        Save-Picture "$where, songs" $window
      }
      Step "${where}: a song that cannot play says so" {
        if ((Get-Engine) -eq 'ready') { return }
        $row = Find 'Slow Water*' 'ListItem' $window
        $row.SetFocus(); Send-Key 'Enter'
        Start-Sleep -Seconds 1
        Save-Picture "$where, a song without an engine" $window
        $said = @(Find-All '*' 'Text' $window | ForEach-Object { $_.Current.Name } | Where-Object { $_ -match 'cannot play|Nothing can play|einstall' })
        Write-Line "  '$($said -join ' / ')'"
        Assert $said 'Nothing is said.'
        Assert (-not ($said -match 'einstall')) 'It says to install the player again.'
      }
      Step "${where}: back, and a library with nothing in it" {
        foreach ($press in 1..2) { Press (Find 'Back' 'Button' $window); Start-Sleep -Milliseconds 400 }
        $row = Find 'Empty shelf*' 'ListItem' $window
        $row.SetFocus(); Send-Key 'Enter'
        $box = Get-Box 'There is nothing here.' 'Text' $window
        Save-Picture "$where, an empty library" $window
        $frame = [Desk]::FrameOf($window); $middle = ($box.Top + $box.Bottom) / 2
        $list = (Find-Id 'Rows' $window).Current.BoundingRectangle
        Write-Line "  the message is at $middle in a list from $($list.Top) to $($list.Bottom)"
        Assert ($middle -gt $list.Top -and $middle -lt $list.Top + 0.65 * $list.Height) 'The message is at the edge of the window.'
      }
      Close-Window $window
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Set-Size $MainWindow $look.Width $look.Height
      Step "${where}: the films are on Home, as many as fit" {
        Find 'Continue on Jellyfin' 'Text' $MainWindow | Out-Null
        Wait-For 'the cards' { Find-All 'Northern Harbour*' 'Button' $MainWindow } 15 | Out-Null
        Close-Notice
        Move-HomeToEnd
        Start-Sleep -Seconds 1
        Save-Picture "$where, films on Home" $MainWindow
        $frame = [Desk]::FrameOf($MainWindow)
        $shown = @(Find-All '*' 'Button' $MainWindow | Where-Object { $_.Current.Name -match '^(Northern Harbour|The Astonishingly|Pilot|Lanterns|Second Snow|The Orchard Wall|Cold Front|Marram|Slack Water)\b' })
        $shown | ForEach-Object { Write-Line "  '$($_.Current.Name)' $($_.Current.BoundingRectangle)" }
        Assert ($shown.Count -ge 3) "There are $($shown.Count) cards."
        foreach ($card in $shown) { Assert (-not $card.Current.BoundingRectangle.IsEmpty -and $card.Current.BoundingRectangle.Right -le $frame.Right - 16) "'$($card.Current.Name)' is cut off." }
      }
      Step "${where}: a card by keyboard, without an engine" {
        $card = Find 'Northern Harbour*' 'Button' $MainWindow
        $card.SetFocus(); Send-Key 'Enter'
        Start-Sleep -Seconds 1
        Save-Picture "$where, a film without an engine" $MainWindow
        Assert (-not $Player.HasExited) 'The player is gone.'
        if ((Get-Engine) -ne 'ready') {
          Find "Couldn't open *Northern Harbour*" 'Text' $MainWindow | Out-Null
          Find 'Nothing can play on this machine. The main window of OK Player says why.' 'Text' $MainWindow | Out-Null
        }
        Send-Key 'Esc'
        Wait-Gone "Couldn't open *Northern Harbour*" 'Text'
        Wait-Focus 'Northern Harbour*'
      }
      Step "${where}: a private session hides the films, and the row keeps its place" {
        Move-HomeToEnd
        $before = (Get-Box 'Open URL' 'Button' $MainWindow).Y
        Move-HomeToEnd 0
        Switch-Private
        Move-HomeToEnd
        Wait-For 'the films to be gone' { -not (Test-Shown 'Northern Harbour*' 'Button' $MainWindow) } 5 | Out-Null
        $message = (Find-Id 'JellyfinShelfMessage' $MainWindow).Current.Name
        Save-Picture "$where, a private session" $MainWindow
        Assert ($message -eq 'Not shown in a private session.') "It says '$message'."
        $after = (Get-Box 'Open URL' 'Button' $MainWindow).Y
        Assert ([double]::IsFinite($before) -and [Math]::Abs($before - $after) -lt 1) "Open URL went from $before to $after."
      }
      Stop-Player
    }
    Write-Calls $server
  } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; $server.Dispose() }
}

Scenario 'play-next' {
  foreach ($look in $Looks) {
    $where = Get-LookName $look
    try {
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Start-Player
      Set-Size $MainWindow $look.Width $look.Height
      $none = 'No video is playing. Play something first, then choose what comes next.'
      foreach ($case in @('the first card', "Resume, $($Films[0])"), @('Recent', "$($Films[1])*"), @('an online video', 'A walk by the sea*')) {
        Step "${where}: Play Next of $($case[0]), while nothing plays" {
          (Find $case[1] 'Button' $MainWindow).SetFocus()
          Send-Key 'Menu'
          Press (Find 'Play Next' 'MenuItem')
          Find $none 'Text' $MainWindow | Out-Null
          Save-Picture "$where, $($case[0])" $MainWindow
          $box = Get-Box $none 'Text' $MainWindow; $frame = [Desk]::FrameOf($MainWindow)
          Write-Line "  the message is $($box.Width) wide in a window of $($frame.Right - $frame.Left)"
          $lines = [Math]::Round($box.Height / (17.5 * $look.Size / 100))
          Write-Line "  in $lines line(s), $($box.Height) high"
          Assert ($box.X -ge $frame.Left + 16 -and $box.Right -le $frame.Right - 16) 'The message goes over the edge.'
          Assert ($box.Width * $lines -ge ($look.Size -eq 200 ? 755 : 410)) 'The message is cut off.' # on one line it is 778 or 421 wide
          Wait-Gone $none 'Text' 5
        }
      }
      Step "${where}: Play Next of a row of History" {
        Press (Find 'History' 'Button' $MainWindow)
        Press (Find "More, $($Films[1])" 'Button' $MainWindow)
        Wait-For 'the menu' { Test-Shown 'Play Next' 'MenuItem' } | Out-Null
        Start-Sleep -Milliseconds 400
        Save-Picture "$where, the menu of a row" $MainWindow
        Write-Line "  $((Get-MenuTexts) -join ', ')"
        Press (Find 'Play Next' 'MenuItem')
        Find $none 'Text' $MainWindow | Out-Null
        Save-Picture "$where, a row of History" $MainWindow
      }
      Step "${where}: a film whose folder has gone meanwhile" {
        $film = Get-FilmPath $Films[1]
        Rename-Item $film "$film.away"
        try {
          Wait-Gone $none 'Text' 5
          Press (Find "More, $($Films[1])" 'Button' $MainWindow)
          Press (Find 'Play Next' 'MenuItem')
          Find "*$($Films[1])*cannot be opened. Its folder may be away, or the file was moved." 'Text' $MainWindow | Out-Null
          Save-Picture "$where, a film that is gone" $MainWindow
        } finally { Rename-Item "$film.away" $film }
      }
      Stop-Player
    } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
  }
}

# The service that separates the voice: its address, its token, and what the test of the connection says.
Scenario 'karaoke' {
  $service = [FakeServer]::new()
  $service.Json('^GET /me\|Bearer good-token', '{"subject":"m","state":"machine_bearer"}')
  $service.Json('^GET /me', '{"detail":"authentication required"}', 401)
  $web = [FakeServer]::new() # something else at that address
  $web.Json('^GET ', '<html>router</html>')
  $gone = [FakeServer]::new(); $closed = $gone.Port; $gone.Dispose()
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Start-Player
      $window = Open-YouTubeSettings
      Set-Size $window ($look.Width -eq 760 ? 760 : 1000) 760
      $says = { (Find-Id 'ServiceText' $window).Current.Name }
      $try = {
        param([string]$Address, [string]$Token, [string]$Button, [string]$Wanted, [string]$Picture)
        Set-Field 'UrlBox' $Address $window
        if ($Token) { Set-Field 'TokenBox' $Token $window }
        Press (Find-Id $Button $window)
        try { Wait-For "'$Wanted'" { (& $says) -like $Wanted } 20 | Out-Null } finally { Write-Line "  '$(& $says)'"; Show-Element (Find-Id 'ServiceText' $window); Save-Picture "$where, $Picture" $window }
      }
      Step "${where}: the section, before a service is set up" {
        Show-Element (Find-Id 'ClearButton' $window)
        Save-Picture "$where, not set up" $window
        Find 'KARAOKE SERVICE' 'Text' $window | Out-Null
        Assert ((& $says) -eq 'Karaoke service is not set up. Enter the service URL to turn karaoke on') "It says '$(& $says)'."
        Assert (-not (Find-Id 'RemoveTokenButton' $window).Current.IsEnabled) 'A token can be removed.'
        $frame = [Desk]::FrameOf($window)
        foreach ($id in 'UrlBox', 'TokenBox', 'SaveButton', 'TestButton', 'RemoveTokenButton', 'ClearButton') {
          $box = (Find-Id $id $window).Current.BoundingRectangle
          Write-Line "  ${id}: $box"
          Assert ($box.Right -le $frame.Right - 46) "$id is cut off." # the margin of the page
        }
      }
      Step "${where}: an address that is none is refused" { & $try 'example' '' 'SaveButton' 'Karaoke service URL must start with http*' 'not an address' }
      Step "${where}: a service that wants a token" { & $try "http://127.0.0.1:$($service.Port)" '' 'SaveButton' '*' 'saved'; & $try "http://127.0.0.1:$($service.Port)" '' 'TestButton' 'Karaoke service refused access. This network is not trusted*' 'no token' }
      Step "${where}: a token it takes" { & $try "http://127.0.0.1:$($service.Port)" 'good-token' 'TestButton' 'Connected*Service token*' 'connected'; Assert ((Find-Id 'RemoveTokenButton' $window).Current.IsEnabled) 'The token cannot be removed.' }
      Step "${where}: the token is not shown" {
        $names = @(Find-All '*' '' $window | ForEach-Object { $_.Current.Name })
        Assert (-not ($names -like '*good-token*')) 'It can be read.'
      }
      Step "${where}: something else at that address" { & $try "http://127.0.0.1:$($web.Port)" '' 'TestButton' 'This address did not answer like a karaoke service*' 'another server' }
      Step "${where}: nothing at that address" { & $try "http://127.0.0.1:$closed" '' 'TestButton' 'Karaoke service is unreachable. Nothing answers at this address' 'unreachable' }
      Step "${where}: the token goes, and the cache is empty" {
        Press (Find-Id 'RemoveTokenButton' $window)
        Wait-For 'the token to be gone' { -not (Find-Id 'RemoveTokenButton' $window).Current.IsEnabled } | Out-Null
        Press (Find-Id 'ClearButton' $window)
        Find 'No karaoke tracks to remove' 'Text' $window | Out-Null
        Show-Element (Find-Id 'CacheText' $window)
        Save-Picture "$where, the cache" $window
      }
      Step "${where}: an empty address switches it off" { & $try '' '' 'SaveButton' 'Karaoke service is not set up*' 'switched off' }
      Stop-Player
    }
    Step 'the journal of the player has neither the token nor the address' {
      # The journals of the scenario are still there: they are moved when it ends.
      Assert (-not ((Read-Logs) -match 'good-token|127\.0\.0\.1')) 'It has.'
    }
    if ($engine = Get-Engine) { if ($engine -ne 'ready') { Skip 'Karaoke in the panel of the lyrics' "It is there only while a song plays. $engine" } }
  } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; foreach ($one in $service, $web) { $one.Dispose() } }
}

# A settings file that a newer OK Player has written. It is never changed, and the reason is the right one.
Scenario 'newer-settings' {
  $file = Join-Path $Profiles 'settings.json'
  $notice = 'Your settings are from a newer OK Player. They are kept; defaults are used'
  $personal = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      Set-ItemProperty $personal AppsUseLightTheme ($look.Theme -eq 'Dark' ? 0 : 1) -Type DWord # the defaults follow Windows
      New-Profile
      '{"version":99,"appearance":{"theme":"Dark","mood":"calm"},"advanced":{"keybindings":"open-file=F7"},"tomorrow":[1,2,3]}' | Set-Content $file
      $before = Get-FileHash $file
      Start-Player
      Step "${where}: the player says so, once" {
        Find $notice 'Text' $MainWindow -Seconds 5 | Out-Null
        Save-Picture "$where, the message" $MainWindow
        $box = Get-Box $notice 'Text' $MainWindow; $frame = [Desk]::FrameOf($MainWindow)
        Assert ($box.X -ge $frame.Left + 16 -and $box.Right -le $frame.Right - 16) 'The message goes over the edge.'
        Wait-Gone $notice 'Text' 10
      }
      Step "${where}: a setting that is changed leaves the file as it is" {
        Press (Find 'Settings' 'Button' $MainWindow)
        $script:Settings = Wait-Window 'Settings*'
        Set-Size $Settings ($look.Width -eq 760 ? 760 : 1000) 760
        Select-Page 'Playback' $Settings
        $switch = Wait-For 'a switch' { Find-All '' 'Button' $Settings | Where-Object {
            $_.Current.IsEnabled -and $_.GetSupportedPatterns() -contains [System.Windows.Automation.TogglePattern]::Pattern } | Select-Object -First 1 }
        $switch.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle()
        Start-Sleep -Seconds 2
        Save-Picture "$where, a changed setting" $Settings
        Assert ((Get-FileHash $file).Hash -eq $before.Hash) 'The file has changed.'
      }
      Step "${where}: Shortcuts gives the right reason" {
        Select-Page 'Shortcuts' $Settings
        Save-Picture "$where, Shortcuts" $Settings
        $said = @(Find-All '*settings*' 'Text' $Settings | ForEach-Object { $_.Current.Name })
        Write-Line "  '$($said -join ' / ')'"
        Assert (-not ($said -like '*file is in use*')) 'It says that the file is in use, and offers to try again.'
        Find "Your settings are from a newer OK Player, so your shortcuts can't be shown or changed here. They are kept." 'Text' $Settings -Seconds 3 | Out-Null
        Assert (-not (Test-Shown 'Try again' 'Button' $Settings)) 'It offers to try again.'
      }
      Step "${where}: the keys that cannot be changed look like it" {
        [Desk]::SetCursorPos(5, 1000) | Out-Null
        Start-Sleep -Milliseconds 400
        $faults = foreach ($name in 'Space', 'Add', 'Reset') {
          $button = Find-All $name 'Button' $Settings | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -First 1
          $ratio = (Get-Contrast $button).Ratio
          Write-Line ("  {0}: {1:0.0}, enabled: {2}" -f $name, $ratio, $button.Current.IsEnabled)
          if ($ratio -gt 4) { "$name ({0:0.0})" -f $ratio }
          if ($ratio -lt 1.5) { "$name cannot be seen" }
        }
        Assert (-not $faults) "These look as if they could be pressed: $($faults -join ', ')."
      }
      Step "${where}: every other page says that changes are not saved" {
        foreach ($page in 'Appearance', 'Playback', 'Subtitles', 'Video', 'Audio', 'Integration', 'Advanced', 'About') {
          Select-Page $page $Settings
          $line = 'Your settings are from a newer OK Player and are kept as they are. Changes to them last until the player closes and are not saved.'
          $box = Get-Box $line 'Text' $Settings; $frame = [Desk]::FrameOf($Settings)
          Save-Picture "$where, $page" $Settings
          Assert ($box.Top -ge $frame.Top + 42 -and $box.Bottom -le $frame.Bottom -and $box.Right -le $frame.Right - 16) "On $page it is cut off."
          Assert (-not (Test-Shown 'Try again' 'Button' $Settings)) "$page offers to try again."
        }
      }
      Stop-Player
      Step "${where}: the file is the same after the player has closed" { Assert ((Get-FileHash $file).Hash -eq $before.Hash) 'The file has changed.' }
    }
  } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; Set-ItemProperty $personal AppsUseLightTheme 1 -Type DWord }
}

# --- YouTube without YouTube ---------------------------------------------------------------------------------------
# Three of these scenarios need a build made for them: its engine plays without a picture, and it asks the address in
# OKP_UI_CHECK_YOUTUBE instead of YouTube. OKP_UI_CHECK_STAND_IN=1 says that this is such a build. Its sign-in window
# opens no page; when the player starts with OKP_UI_CHECK_SIGN_IN=1, that window signs in by itself with made-up cookies.
$StandIn = $env:OKP_UI_CHECK_STAND_IN -eq '1'
$NoStandIn = 'It needs the build with a stand-in for YouTube.'

function Save-YouTubeSignIn([switch]$Expired) {
  $until = $Expired ? 1700000000 : 4102444800
  $text = "# Netscape HTTP Cookie File`n" + (('SAPISID', 'LOGIN_INFO' | ForEach-Object { ".youtube.com`tTRUE`t/`tTRUE`t$until`t$_`tnothing`n" }) -join '') +
    "# OK Player: subscriptions $([guid]::NewGuid().ToString('N'))`n"
  New-Item -ItemType Directory -Force $LocalData | Out-Null
  [IO.File]::WriteAllBytes((Join-Path $LocalData 'youtube-account.bin'),
    [System.Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($text), $null, 'CurrentUser'))
}

$Channels = @('Harbour Radio', 'The Municipal Workshop for Clocks, Barometers and Other Instruments', 'Ida Marsh', 'Slow Kitchen', 'North Pier') +
  @(6..24 | ForEach-Object { "Channel number $_" })
function Get-ChannelId([int]$Number) { 'UC{0:d22}' -f $Number }
function New-Video([int]$Number, [string]$Title, [int]$Channel, [string]$Length, [string]$Age, [int]$Percent = 0) {
  $video = @{ videoId = 'uicheck{0:d4}' -f $Number; title = @{ simpleText = $Title }; lengthText = @{ simpleText = $Length }
    ownerText = @{ runs = @(@{ text = $Channels[$Channel - 1]; navigationEndpoint = @{ browseEndpoint = @{ browseId = Get-ChannelId $Channel } } }) }
    publishedTimeText = @{ simpleText = $Age }; viewCountText = @{ simpleText = '12,408 views' } }
  if ($Percent) { $video.thumbnailOverlays = @(@{ thumbnailOverlayResumePlaybackRenderer = @{ percentDurationWatched = $Percent } }) }
  @{ videoRenderer = $video }
}
$Uploads = @(
  New-Video 1 'Fog over the harbour' 1 '12:30' '2 hours ago' 40
  New-Video 2 'How a tide clock is taken apart, cleaned, oiled and put together again without losing a single screw' 2 '1:02:03' '5 hours ago'
  New-Video 3 'Marram' 3 '3:41' '1 day ago' 75
  New-Video 4 'Soup for eleven' 4 '24:10' '2 days ago'
  New-Video 5 'The pier in winter' 5 '8:05' '3 days ago'
  New-Video 6 'Barometers, part two' 2 '41:00' '4 days ago' 10
  New-Video 7 'Bread' 4 '15:00' '6 days ago'
)
$Found = @(New-Video 21 'Tide tables explained' 5 '9:12' '1 year ago'; New-Video 22 'A low tide walk' 1 '18:44' '3 weeks ago')

# What YouTube would answer. Each request goes to one of two addresses, and what it asks for is inside.
function Set-YouTubeAnswers([FakeServer]$Server, [switch]$Empty, [switch]$Refused, [switch]$NoChannel) {
  $json = { param($items) @{ contents = @($items) } | ConvertTo-Json -Depth 20 -Compress }
  $Server.Forget()
  # The web page says which channel of the account is active.
  if (-not $NoChannel) {
    $Server.Bytes('^GET /(\?|\|)', 'text/html', [Text.Encoding]::UTF8.GetBytes(
        '<html><script>ytcfg.set({"LOGGED_IN":true,"SESSION_INDEX":"0","DATASYNC_ID":"123456789012345678901||"});</script></html>'))
  }
  if ($Refused) { $Server.Inside('^POST /youtubei/v1/browse', '"browseId":"FE', '{}', 401) }
  $Server.Inside('^POST /youtubei/v1/browse', '"browseId":"FEsubscriptions"', (& $json ($Empty ? @() : $Uploads)))
  $Server.Inside('^POST /youtubei/v1/browse', '"browseId":"FEchannels"', (& $json ($Empty ? @() : @(
      for ($i = 1; $i -le $Channels.Count; $i++) { @{ channelRenderer = @{ channelId = Get-ChannelId $i; title = @{ simpleText = $Channels[$i - 1] } } } }))))
  $Server.Inside('^POST /youtubei/v1/browse', '"browseId":"UC0+4"', (& $json @($Uploads | Where-Object { $_.videoRenderer.ownerText.runs[0].text -eq 'Slow Kitchen' })))
  $Server.Inside('^POST /youtubei/v1/search', '"query":"tide"', (& $json $Found))
}

function Get-VideoRows([IntPtr]$Window) {
  @((Find-Id 'Videos' $Window).FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition) |
    Where-Object { $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::ListItem })
}
function Find-Video([string]$Title, [IntPtr]$Window) {
  Wait-For "the video '$Title'" { Get-VideoRows $Window | Where-Object { $_.Current.Name -like "$Title*" } | Select-Object -First 1 }
}
function Get-Inside($Element, [string]$Name, [string]$Type) {
  $condition = [System.Windows.Automation.AndCondition]::new([System.Windows.Automation.PropertyCondition]::new($ByName, $Name),
    [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::$Type))
  $Element.FindFirst($Descendants, $condition)
}
function Get-Bars([IntPtr]$Window) { # of what was watched, by the video
  $condition = [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::ProgressBar)
  @(Get-VideoRows $Window | Where-Object { $_.FindFirst($Descendants, $condition) } | ForEach-Object { $_.Current.Name })
}
function Open-Feed([string]$Name, [IntPtr]$Window) {
  $row = Wait-For "the feed '$Name'" {
    (Find-Id 'Side' $Window).FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition) |
      Where-Object { $_.Current.Name -match "^$([regex]::Escape($Name))(, \d+ not watched)?$" -and $_.Current.IsEnabled } | Select-Object -Last 1 }
  try { $row.GetCurrentPattern([System.Windows.Automation.ScrollItemPattern]::Pattern).ScrollIntoView() } catch { }
  Press $row
}
function Click($Element) {
  $box = $Element.Current.BoundingRectangle
  [Desk]::Move([int]($box.X + $box.Width / 2), [int]($box.Y + $box.Height / 2))
  [Desk]::Mouse(0x2); [Desk]::Mouse(0x4)
  Start-Sleep -Milliseconds 400
}

# The words in place of the videos: in the window as a whole, and not over what is above them.
function Assert-Message([string]$Where, [string]$Title, [string]$Hint, [string]$Button, [IntPtr]$Window) {
  Find $Title 'Text' $Window -Seconds 15 | Out-Null
  Save-Picture "$Where, $Title" $Window
  Write-Line "  '$((Find-Id 'PlaceholderHint' $Window).Current.Name)'"
  $frame = [Desk]::FrameOf($Window)
  $above = (Find-Id 'SortBox' $Window).Current.BoundingRectangle
  $side = (Find-Id 'Side' $Window).Current.BoundingRectangle
  $boxes = @((Get-Box $Title 'Text' $Window), (Get-Box $Hint 'Text' $Window))
  if ($Button) { $boxes += Get-Box $Button 'Button' $Window }
  foreach ($box in $boxes) {
    Assert ($box.Top -ge $above.Bottom -and $box.Bottom -le $frame.Bottom - 8) "It does not fit in height: $box under $above, in a window that ends at $($frame.Bottom)."
    Assert ($box.Left -ge $side.Right -and $box.Right -le $frame.Right - 8) "It does not fit in width: $box."
  }
  Assert ($boxes[0].Bottom -le $boxes[1].Top + 1) 'The heading is over the text.'
  if ($Button) { Assert ($boxes[1].Bottom -le $boxes[2].Top + 1) 'The text is over the button.' }
}

$Later = '…'
# As it is without an account. Nothing is asked for here, and the button is not pressed: its window goes to Google.
Scenario 'youtube-signed-out' {
  $lock = $null
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      foreach ($case in 'no account', 'an account that has ended', 'another player') {
        New-Profile -Theme $look.Theme
        if ($case -eq 'an account that has ended') { Save-YouTubeSignIn -Expired }
        if ($case -eq 'another player') {
          New-Item -ItemType Directory -Force $LocalData | Out-Null
          $lock = [IO.File]::Open((Join-Path $LocalData 'youtube-account.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
        }
        Start-Player
        Step "${where}: Subscriptions with $case" {
          $script:Tube = Open-Other 'YouTube'
          Set-Size $Tube $look.Width $look.Height
          Open-Feed 'Subscriptions' $Tube
          if ($case -eq 'no account') {
            Assert-Message $where 'See your subscriptions here' 'Connect YouTube to see new videos*' "Connect YouTube$Later" $Tube
          } elseif ($case -eq 'another player') {
            Assert-Message $where 'Your subscriptions are in the other OK Player' 'Another OK Player that is already running*' '' $Tube
          } else {
            Assert-Message $where 'Your YouTube sign-in has expired' 'Sign in again to see new videos*' "Sign in again$Later" $Tube
          }
        }
        if ($case -eq 'no account') {
          Step "${where}: Subscriptions in a private session" {
            Switch-Private
            [Desk]::SetForegroundWindow($Tube) | Out-Null
            Open-Feed 'Subscriptions' $Tube
            Assert-Message $where 'Subscriptions are closed in a private session' 'A private session does not use*' '' $Tube
          }
        }
        Stop-Player
        if ($lock) { $lock.Dispose(); $lock = $null }
      }
    }
  } finally { if ($lock) { $lock.Dispose() }; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
}

Scenario 'youtube-subscriptions' {
  if (-not $StandIn) { Skip 'Subscriptions of an account' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      Start-Player
      $window = Open-Other 'YouTube'
      Set-Size $window $look.Width $look.Height
      Step "${where}: Subscriptions lists the videos of the account" {
        Open-Feed 'Subscriptions' $window
        Find-Video 'Fog over the harbour' $window | Out-Null
        Find 'All Channels' '' $window | Out-Null
        Save-Picture "$where, Subscriptions" $window
        Save-Tree "$where, Subscriptions"
        Write-Line "  $(@(Get-VideoRows $window | ForEach-Object { $_.Current.Name }) -join ' / ')"
        $frame = [Desk]::FrameOf($window)
        foreach ($id in 'SearchBox', 'RefreshButton', 'StatusBox', 'FiltersButton', 'SortBox') {
          $box = (Find-Id $id $window).Current.BoundingRectangle
          Assert ($box.Right -le $frame.Right - 8) "$id goes over the edge."
        }
        $title = (Find-Id 'PageTitle' $window).Current.BoundingRectangle
        Assert ($title.Width -ge 125 * $look.Size / 100) "The title of the page has $($title.Width) to be read in."
        $title = Get-Inside (Find-Video 'Fog over the harbour' $window) 'Fog over the harbour' 'Text'
        Assert ($title.Current.BoundingRectangle.Width -ge 60) "A title has $($title.Current.BoundingRectangle.Width) to be read in."
        # The end of a name that goes on: nothing, or the points on the line, and not the upper half of a letter.
        $barometers = Find-Video 'Barometers, part two' $window
        Show-Element $barometers # large text leaves few rows on show
        $link = Get-Inside $barometers $Channels[1] 'Hyperlink'
        $box = $link.Current.BoundingRectangle
        $wide = 5 * $look.Size / 100
        $end = Get-Look ([System.Windows.Rect]::new($box.Right - $wide, $box.Top + $box.Height * 0.2, $wide, $box.Height * 0.35))
        Write-Line "  the end of the long name: contrast $($end.Contrast)"
        if ($box.Width -lt 400 * $look.Size / 100) { Assert ($end.Contrast -lt 40) 'The name of the channel breaks off in a letter.' }
      }
      Step "${where}: the words on the buttons are whole" {
        foreach ($id in 'SearchButton', 'FiltersButton') {
          $height = (Find-Id $id $window).Current.BoundingRectangle.Height
          Assert ($height -ge 19 * $look.Size / 100 + 6) "$id is $height high, and its text is cut off."
        }
      }
      Step "${where}: All Channels has every channel, and one opens" {
        Open-Feed 'Slow Kitchen' $window
        Wait-For 'the page of the channel' { (Find-Id 'PageTitle' $window).Current.Name -eq 'Slow Kitchen' } | Out-Null
        Find-Video 'Soup for eleven' $window | Out-Null
        Wait-For 'only its videos' { @(Get-VideoRows $window).Count -eq 2 } | Out-Null
        Save-Picture "$where, a channel" $window
      }
      Step "${where}: a search, and back to Subscriptions" {
        (Find 'Filter this list, Enter searches YouTube' 'Edit' $window).SetFocus()
        Send-Text 'tide'
        Send-Key 'Enter'
        Find-Video 'Tide tables explained' $window | Out-Null
        Find 'YouTube results for*tide*' 'Text' $window | Out-Null
        Save-Picture "$where, a search" $window
        Open-Feed 'Subscriptions' $window
        Find-Video 'Fog over the harbour' $window | Out-Null
        Assert ((Find-Id 'PageTitle' $window).Current.Name -eq 'Subscriptions') 'The page has another title.'
      }
      Step "${where}: Clear watch history takes the bars away and leaves the lists" {
        foreach ($mark in @('Fog over the harbour', 'Watch Later'), @('Marram', 'Favorite')) {
          (Get-Inside (Find-Video $mark[0] $window) $mark[1] 'Button').GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle()
          Start-Sleep -Milliseconds 600
        }
        $before = Get-Bars $window
        Write-Line "  bars before: $($before -join ' / ')"
        Assert ($before.Count -ge 2) 'There are no bars to begin with.'
        $settings = Open-Other 'Settings*'
        Select-Page 'Integration' $settings
        $clear = Find "Clear watch history$Later" 'Button' $settings
        Show-Element $clear
        Press $clear
        Press (Find 'Clear' 'Button' $settings)
        Find 'Cleared *' 'Text' $settings | Out-Null
        [Desk]::SetForegroundWindow($window) | Out-Null
        Wait-For 'the bars to go' { @(Get-Bars $window).Count -eq 0 } 5 | Out-Null
        Save-Picture "$where, after Clear watch history" $window
        Open-Feed 'Watch Later' $window
        Find-Video 'Fog over the harbour' $window | Out-Null
        Save-Picture "$where, Watch Later" $window
        Open-Feed 'Favorites' $window
        Find-Video 'Marram' $window | Out-Null
        Close-Window $settings
      }
      Stop-Player
      New-Profile -Theme $look.Theme
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server -Empty
      Start-Player
      $window = Open-Other 'YouTube'
      Set-Size $window $look.Width $look.Height
      Step "${where}: an account with nothing in it" {
        Open-Feed 'Subscriptions' $window
        Assert-Message $where 'No matching videos' '*These are the subscriptions of the channel that was active on YouTube when you signed in.' '' $window
        Assert (-not (Test-Shown '*could not find out*' 'Text' $window)) 'It says that the channel is not known.'
      }
      Step "${where}: YouTube refuses the account" {
        Set-YouTubeAnswers $server -Refused
        Press (Find-Id 'RefreshButton' $window)
        Assert-Message $where 'Your YouTube sign-in has expired' 'Sign in again to see new videos*' "Sign in again$Later" $window
      }
      if ($look.Width -eq 760) {
        Stop-Player
        New-Profile -Theme $look.Theme
        Save-YouTubeSignIn
        Set-YouTubeAnswers $server -NoChannel
        Start-Player
        $window = Open-Other 'YouTube'
        Set-Size $window $look.Width $look.Height
        Step "${where}: it says when the channel of the account is not known, and still shows videos" {
          Open-Feed 'Subscriptions' $window
          $first = Find-Video 'Fog over the harbour' $window
          $note = (Find 'These are the subscriptions of the personal channel of your Google account.*' 'Text' $window).Current.BoundingRectangle
          Save-Picture "$where, a channel that is not known" $window
          $row = $first.Current.BoundingRectangle
          Assert ($note.Bottom -le $row.Top + 1) 'The line is over the videos.'
          Assert ($row.Bottom -le [Desk]::FrameOf($window).Bottom) 'Not one video is whole.'
        }
      }
      Stop-Player
    }
    Write-Calls $server
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
}

# A yt-dlp that asks nobody: every video is the first film. Its folder goes with the profile.
function Save-YtDlp([int]$Port, [int]$Wait, [switch]$Refuse, [string]$SignInFor) { # the video that asks for a sign-in
  $tools = New-Item -ItemType Directory -Force (Join-Path $LocalData 'tools')
  $built = Join-Path $env:TEMP 'ui-check-yt-dlp.exe'
  if (-not (Test-Path $built)) {
    $source = Join-Path $env:TEMP 'ui-check-yt-dlp.cs'
    @'
using System; using System.IO; using System.Text; using System.Threading;
static class Program
{
    static string After(string[] args, string name) { int at = Array.IndexOf(args, name); return at < 0 ? null : args[at + 1]; }
    static void Main(string[] args)
    {
        string[] told = File.ReadAllLines(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "stand-in.txt"));
        string film = told[0], address = told[1]; int wait = int.Parse(told[2]);
        string url = args[args.Length - 1], id = url.Substring(url.IndexOf("v=") + 2, 11);
        var output = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)) { AutoFlush = true };
        if (Array.IndexOf(args, "--dump-single-json") >= 0)
        {
            Thread.Sleep(wait);
            if (told[3] == "refuse") { Console.Error.WriteLine("ERROR: [youtube] " + id + ": Video unavailable. This video has been removed by the uploader"); Environment.Exit(1); }
            if (told[3] == id && Array.IndexOf(args, "--cookies") < 0) { Console.Error.WriteLine("ERROR: [youtube] " + id + ": Sign in to confirm your age. This video may be inappropriate for some users."); Environment.Exit(1); }
            output.Write("{\"id\":\"" + id + "\",\"title\":\"The page of " + id + "\",\"channel\":\"Harbour Radio\",\"duration\":600,\"availability\":\"public\","
                + "\"is_live\":false,\"live_status\":\"not_live\",\"ext\":\"mkv\",\"vcodec\":\"h264\",\"acodec\":\"aac\",\"height\":720,\"fps\":5,\"url\":\"" + address + "\"}");
            return;
        }
        string target = Path.Combine(After(args, "--paths"), After(args, "--output").Replace("%(ext)s", "mkv"));
        byte[] all = File.ReadAllBytes(film);
        using (var file = File.Create(target + ".part"))
            for (int part = 0; part < 20; part++)
            {
                int from = (int)((long)all.Length * part / 20), to = (int)((long)all.Length * (part + 1) / 20);
                file.Write(all, from, to - from);
                output.WriteLine("OKP-PROGRESS\t" + to + "\t" + all.Length + "\tNA");
                Thread.Sleep(150);
            }
        File.Move(target + ".part", target);
        output.WriteLine("OKP-OUTPUT\t\"" + target.Replace("\\", "\\\\") + "\"");
        output.WriteLine("OKP-META\t" + id + "\t600\t720\th264\taac\t5\tpublic\tFalse\tnot_live\tFalse");
    }
}
'@ | Set-Content $source
    & powershell.exe -NoProfile -Command "Add-Type -TypeDefinition (Get-Content -Raw '$source') -OutputAssembly '$built' -OutputType ConsoleApplication"
    if (-not (Test-Path $built)) { throw 'The stand-in for yt-dlp was not built.' }
  }
  Copy-Item $built (Join-Path $tools 'yt-dlp.exe') -Force
  @((Get-FilmPath $Films[0]), "http://127.0.0.1:$Port/film.mkv", $Wait, ($Refuse ? 'refuse' : $SignInFor ? $SignInFor : 'play')) | Set-Content (Join-Path $tools 'stand-in.txt')
}

function Get-UpNext { # the titles, from the top
  $list = Find-Id 'UpNextList' $MainWindow
  $condition = [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::Text)
  @($list.FindAll($Descendants, $condition) | Where-Object { $_.Current.Name -match '[a-z]' -and $_.Current.Name -cne 'NEXT' -and $_.Current.Name -ne 'Drag to reorder' } |
    Sort-Object { $_.Current.BoundingRectangle.Y } | ForEach-Object { $_.Current.Name })
}

function Test-UpNext { [bool](Find-All '' '' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'UpNextList' }) }
function Open-UpNext { # false while there is no button for it
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  if (Test-UpNext) { return $true }
  $frame = [Desk]::FrameOf($MainWindow)
  [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int](($frame.Top + $frame.Bottom) / 2)) # the controls come
  Start-Sleep -Milliseconds 300
  $button = Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ChaptersButton' } | Select-Object -First 1
  if (-not $button) { return $false }
  Press $button
  Start-Sleep -Milliseconds 700
  if (-not (Test-UpNext)) { Click (Find 'Up Next' 'Text' $MainWindow) }
  Test-UpNext
}

Scenario 'youtube-up-next' {
  if (-not $StandIn) { Skip 'Add to Up Next' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $film = [IO.File]::ReadAllBytes((Get-FilmPath $Films[0]))
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', $film)
      Save-YtDlp $server.Port 15000
      Start-Player
      Write-Line "The engine: $(Get-Engine)"
      Set-Size $MainWindow $look.Width $look.Height
      $window = Open-Other 'YouTube'
      Set-Size $window $look.Width $look.Height
      Open-Feed 'Subscriptions' $window
      $add = {
        param([string]$Title, [string]$Says)
        [Desk]::SetForegroundWindow($window) | Out-Null
        $row = Find-Video $Title $window
        try { Show-Element $row } catch { }
        Press (Get-Inside $row 'Video and channel options' 'Button')
        Press (Find 'Add to Up Next' 'MenuItem')
        $said = Find $Says 'Text' $window -Seconds 4
        Write-Line "  '$($said.Current.Name)'"
        Save-Picture "$where, added $Title" $window
        $box = $said.Current.BoundingRectangle; $frame = [Desk]::FrameOf($window)
        Assert ($box.X -ge $frame.Left + 8 -and $box.Right -le $frame.Right - 8) 'The message goes over the edge.'
      }
      Step "${where}: Add to Up Next while nothing plays" { & $add 'Bread' '*playing*' }
      Step "${where}: Add to Up Next while the first video is still looked up" {
        Wait-Gone '*playing*' 'Text' 8
        Press (Find-Video 'Fog over the harbour' $window)
        Start-Sleep -Seconds 1
        & $add 'Marram' '*was added to Up Next.'
        & $add 'Soup for eleven' '*was added to Up Next.'
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        $loading = (Find-Id 'LoadingName' $MainWindow).Current.Name
        Assert ($loading -eq 'Fog over the harbour') "The video that loads is called '$loading'."
        Assert-Caption "$where, while it loads" $MainWindow
        $wide = { $frame = [Desk]::FrameOf($MainWindow); $frame.Right - $frame.Left }
        $before = & $wide
        Click (Find-Id 'MaximizeButton' $MainWindow)
        Wait-For 'the window to fill the screen' { (& $wide) -gt 1800 } 3 | Out-Null
        Click (Find-Id 'MaximizeButton' $MainWindow)
        Wait-For 'the window to be as it was' { (& $wide) -eq $before } 3 | Out-Null
        $open = Open-UpNext
        if (-not $open) {
          Save-Picture "$where, the video is looked up" $MainWindow
          Write-Line '  Up Next cannot be opened yet.'
          return
        }
        $rows = Get-UpNext
        Save-Picture "$where, Up Next while the video is looked up" $MainWindow
        Write-Line "  $($rows -join ' / ')"
        Assert ($rows.Count -eq 3 -and $rows[1] -eq 'Marram' -and $rows[2] -eq 'Soup for eleven') 'Up Next is not as it was put together.'
      }
      Step "${where}: the video has its title in Up Next" {
        Wait-For 'Up Next' { Open-UpNext } 25 | Out-Null
        $rows = Wait-For 'the title' { $rows = Get-UpNext; if ($rows.Count -and $rows[0] -eq 'Fog over the harbour') { , $rows } } 25
        Save-Picture "$where, Up Next while the video plays" $MainWindow
        Write-Line "  $($rows -join ' / ')"
        Assert (-not ($rows -match 'youtube|watch\?')) 'An address is in the list.'
      }
      Step "${where}: a video that is still to come stays where it is" {
        & $add 'Marram' '*is in Up Next already.'
        Wait-For 'Up Next' { Open-UpNext } | Out-Null
        $rows = Get-UpNext
        Assert (($rows[1..2] -join '|') -eq 'Marram|Soup for eleven') "It is now: $($rows -join ' / ')."
      }
      Step "${where}: a video that has played goes to the end" {
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Send-Key 'PageDown'
        Start-Sleep -Seconds 1
        & $add 'Fog over the harbour' '*was added to Up Next.'
        Wait-For 'Up Next' { Open-UpNext } | Out-Null
        $rows = Get-UpNext
        Save-Picture "$where, Up Next after a video was added again" $MainWindow
        Write-Line "  $($rows -join ' / ')"
        Assert ($rows.Count -eq 3 -and $rows[0] -like '*' -and $rows[-1] -match 'uicheck0001|Fog over the harbour') "It is not at the end: $($rows -join ' / ')."
      }
      Stop-Player
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
}

# The words above the sign-in page. The build for this does not go to Google.
Scenario 'youtube-sign-in-text' {
  if (-not $StandIn) { Skip 'the text of the sign-in window' $NoStandIn; return }
  try {
    foreach ($case in @(1920, 1080, 100, 'Light'), @(1920, 1080, 200, 'Dark'), @(1366, 768, 100, 'Dark'), @(1366, 768, 200, 'Light')) {
      $width, $height, $size, $theme = $case
      $where = "$theme, text $size %, a screen of ${width}x$height"
      Set-TextSize $size
      Write-Line "  $([Desk]::Resolution($width, $height))"
      New-Profile -Theme $theme
      Start-Player
      Step "${where}: the text of the sign-in window" {
        $screen = [System.Windows.Forms.Screen]::PrimaryScreen
        Assert ($screen.Bounds.Width -eq $width) "The screen is $($screen.Bounds)."
        $settings = Open-YouTubeSettings
        Press (Find-Id 'YouTubeSignInButton' $settings)
        $window = Wait-Window 'Sign in to YouTube'
        $about = Find-Id 'About' $window
        $text = $about.Current.BoundingRectangle; $all = [Desk]::FrameOf($window)
        $page = $all.Bottom - $text.Bottom - 10
        $pattern = $null
        $moves = $about.TryGetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern, [ref]$pattern) -and $pattern.Current.VerticallyScrollable
        Save-Picture "$where, the sign-in" $window
        Write-Line "  the window $($all.Left),$($all.Top) to $($all.Right),$($all.Bottom), the text $($text.Height), the page $page, it scrolls: $moves"
        Assert ($all.Bottom -le $screen.WorkingArea.Bottom -and $all.Right -le $screen.WorkingArea.Right) 'The window goes over the screen.'
        Assert ($page * 2 -gt $all.Bottom - $all.Top) 'The page has less than half of the window.'
        Assert ($moves -eq ($size -eq 200)) "It scrolls: $moves."
        Close-Window $window
        Start-Sleep -Seconds 3 # its browser lets go of the profile
      }
      Stop-Player
    }
  } finally { [Desk]::Resolution(1920, 1080) | Out-Null; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
}

# The player was closed in a YouTube video (#1313): the next start asks YouTube for nothing and says what waits.
Scenario 'youtube-returns' {
  if (-not $StandIn) { Skip 'the YouTube video of the last start' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $film = [IO.File]::ReadAllBytes((Get-FilmPath $Films[0]))
  $heading = 'You stopped in a YouTube video'
  $name = 'The page of uicheck0001'
  $said = { param([string]$Id) (Find-Id $Id $MainWindow).Current.Name }
  $bar = {
    $all = (Find-Id 'WaitingHeading' $MainWindow).Current.BoundingRectangle
    foreach ($id in 'WaitingReason', 'WaitingUpNextButton', 'WaitingButtonText') { $all = [System.Windows.Rect]::Union($all, (Find-Id $id $MainWindow).Current.BoundingRectangle) }
    $all
  }
  $home2 = { [Desk]::SetForegroundWindow($MainWindow) | Out-Null; [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300; Press (Find 'Home' 'Button' $MainWindow) }
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', $film)
      Save-YtDlp $server.Port 300
      Start-Player
      $window = Open-Other 'YouTube'
      Open-Feed 'Subscriptions' $window
      Press (Find-Video 'Fog over the harbour' $window)
      Wait-For 'the video' { (Find-All $name 'Text' $MainWindow) } 20 | Out-Null
      $menu = Get-Inside (Find-Video 'Marram' $window) 'Video and channel options' 'Button'
      Press $menu
      Press (Find 'Add to Up Next' 'MenuItem')
      Start-Sleep -Seconds 7
      Stop-Player
      Save-YtDlp $server.Port 5000 -Refuse
      $calls = $server.Calls.Count
      Start-Player
      Set-Size $MainWindow $look.Width $look.Height
      Step "${where}: Home says what waits, by its name" {
        Find $heading 'Text' $MainWindow | Out-Null
        Save-Picture "$where, a video waits" $MainWindow
        Write-Line "  '$(& $said 'WaitingReason')', $(& $said 'WaitingTime'), '$(& $said 'WaitingButtonText')'"
        Assert ((& $said 'WaitingReason') -eq $name) 'It has another name.'
        Assert ((& $said 'WaitingTime') -match '^0:0[1-9]|^0:1\d') 'It has no place.'
        Assert ((& $said 'WaitingButtonText') -eq 'Play') 'The button is not Play.'
        Assert ($server.Calls.Count -eq $calls -and -not (Get-Process yt-dlp -ErrorAction Ignore)) 'The start has asked for something.'
        $frame = [Desk]::FrameOf($MainWindow); $box = & $bar
        Assert ($box.Left -ge $frame.Left + 8 -and $box.Right -le $frame.Right - 8) "It goes over the edge: $box."
      }
      Step "${where}: the bar does not cover the end of Home" {
        Move-HomeToEnd
        Save-Picture "$where, the end of Home" $MainWindow
        $box = & $bar
        foreach ($button in 'Open file', 'Open URL') { Assert-Apart $button (Get-Box $button 'Button' $MainWindow) $box }
      }
      Step "${where}: Play says what it looks for, and then why it does not play" {
        Press (Find-All 'Play' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
        $loading = Wait-For 'the loading screen' { Find-All '' 'Text' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'LoadingName' } } 4
        $title = $loading.Current.Name
        Save-Picture "$where, the video is looked up" $MainWindow
        Write-Line "  it loads '$title'"
        Assert ($title -eq $name) 'It is not called by its name.'
        $close = Wait-For 'the reason' { Find-All 'Close' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'CloseButton' -and $_.Current.BoundingRectangle.Y -gt 150 } | Select-Object -First 1 } 20
        Save-Picture "$where, the reason" $MainWindow
        Press $close
        Start-Sleep -Milliseconds 700
        Save-Picture "$where, the bar after a refusal" $MainWindow
        Write-Line "  '$(& $said 'WaitingReason')', $(& $said 'WaitingTime'), '$(& $said 'WaitingButtonText')'"
        Assert ((& $said 'WaitingReason').Length -gt 10 -and (& $said 'WaitingReason') -ne $name) 'The bar does not say why.'
        Assert ((& $said 'WaitingButtonText') -eq 'Retry') 'The button is not Retry.'
      }
      Step "${where}: its queue is in Up Next" {
        Press (Find-Id 'WaitingUpNextButton' $MainWindow)
        Start-Sleep -Milliseconds 700
        $rows = Get-UpNext
        Save-Picture "$where, Up Next of the video that waits" $MainWindow
        Write-Line "  $($rows -join ' / ')"
        Press (Find-Id 'WaitingUpNextButton' $MainWindow)
        Assert ($rows.Count -eq 2) "It has $($rows.Count) rows."
        Assert ($rows[0] -eq $name -and $rows[1] -eq 'YouTube video') "It has $($rows -join ' / ')." # History has only the first
      }
      Step "${where}: a song, and back to the video that waits" {
        $time = & $said 'WaitingTime'
        $why = & $said 'WaitingReason'
        $music = Open-Other 'Music' # only a song from there leaves the video waiting
        Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
        (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
        Press (Find 'Play First Light' 'Button' $music)
        Wait-For 'the song' { -not (Test-Shown $heading 'Text' $MainWindow) } 15 | Out-Null
        Start-Sleep -Seconds 1
        Save-Picture "$where, a song plays" $MainWindow
        if (-not (Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ParkedButton' })) { & $home2 }
        $back = Find-Id 'ParkedButton' $MainWindow
        Save-Picture "$where, the video waits behind a song" $MainWindow
        Write-Line "  '$($back.Current.Name)'"
        Assert ($back.Current.Name -like "*$name") 'The way back does not name the video.'
        Press $back
        Find $heading 'Text' $MainWindow | Out-Null
        Save-Picture "$where, back to the video" $MainWindow
        Close-Window $music
        Assert ((& $said 'WaitingTime') -eq $time) "Its place was $time and is $(& $said 'WaitingTime')."
        Assert ((& $said 'WaitingReason') -eq $why) "It said '$why' and says '$(& $said 'WaitingReason')'."
      }
      Step "${where}: X closes it, and the next start has no bar" {
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Find $heading 'Text' $MainWindow -Seconds 2 | Out-Null
        Assert ((& $said 'WaitingButtonText') -eq 'Retry') 'It is not the video that was refused.'
        Send-Key 'X'
        Wait-Gone $heading 'Text' 5
        Stop-Player
        Start-Player
        Start-Sleep -Seconds 3
        Save-Picture "$where, the start after X" $MainWindow
        Assert (-not (Test-Shown $heading 'Text' $MainWindow)) 'It is back.'
      }
      Stop-Player
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
}

# The names in Up Next after a start come from History, and what it does not know keeps its address.
Scenario 'youtube-returns-names' {
  if (-not $StandIn) { Skip 'the names in Up Next after a start' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $name = 'The page of uicheck0001'
  try {
    New-Profile
    Save-YouTubeSignIn
    Set-YouTubeAnswers $server
    $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
    Save-YtDlp $server.Port 300
    Start-Player
    $window = Open-Other 'YouTube'
    Open-Feed 'Subscriptions' $window
    Press (Find-Video 'Fog over the harbour' $window)
    Wait-For 'the video' { Find-All $name 'Text' $MainWindow } 20 | Out-Null
    Press (Get-Inside (Find-Video 'Marram' $window) 'Video and channel options' 'Button')
    Press (Find 'Add to Up Next' 'MenuItem')
    Start-Sleep -Seconds 7
    Stop-Player
    Start-Player
    Set-Size $MainWindow 1280 800
    Press (Find-Id 'WaitingUpNextButton' $MainWindow)
    Start-Sleep -Milliseconds 700
    Step 'the tooltip of a video without a name has its address' {
      $box = (Find 'YouTube video' 'Text' $MainWindow).Current.BoundingRectangle
      [Desk]::Move([int]($box.X + 30), [int]($box.Y + $box.Height / 2))
      $tip = Find '*watch?v=uicheck0003*' '' -Seconds 5
      Save-Picture 'the tooltip of a video without a name' $MainWindow
      Write-Line "  '$($tip.Current.Name)'"
      [Desk]::Move(300, 600)
    }
    Step 'the search finds it by its address' {
      $search = (Find 'Search Up Next' 'Edit' $MainWindow).GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
      $search.SetValue('uicheck0003')
      Wait-For 'one row' { @(Get-UpNext).Count -eq 1 } 5 | Out-Null
      $search.SetValue('')
      Wait-For 'both rows' { @(Get-UpNext).Count -eq 2 } 5 | Out-Null
      Assert (@(Get-UpNext)[0] -eq $name) "It is called '$(@(Get-UpNext)[0])'."
    }
    Step 'a video that is removed from History loses its name at once' {
      Press (Find "More actions, $name" 'Button' $MainWindow)
      Remove-ByMenu
      Wait-For 'the name to go' { @(Get-UpNext)[0] -eq 'YouTube video' } 5 | Out-Null
      Save-Picture 'Up Next after the video was removed from History' $MainWindow
      Assert (@(Get-UpNext).Count -eq 2) 'The queue has changed.'
      $bar = (Find-Id 'WaitingReason' $MainWindow).Current.Name
      $time = (Find-Id 'WaitingTime' $MainWindow).Current.Name
      Write-Line "  the bar says '$bar', $time"
      Assert ($bar -eq 'YouTube video' -and $time -eq '0:00') 'The bar keeps the name or the place.'
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

# What the bar of the video that waits says, and the rows of its queue.
function Get-Waiting {
  Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
  $says = foreach ($id in 'WaitingTime', 'WaitingReason', 'WaitingButtonText') { (Find-Id $id $MainWindow).Current.Name }
  Press (Find-Id 'WaitingUpNextButton' $MainWindow)
  Start-Sleep -Milliseconds 700
  $rows = @(Get-UpNext) -join ' / '
  Press (Find-Id 'WaitingUpNextButton' $MainWindow)
  Start-Sleep -Milliseconds 500
  [pscustomobject]@{ Place = Get-Seconds $says[0]; Rows = $rows; All = "$($says -join ' ') | $rows" }
}

function Get-Seconds([string]$Time) { $all = 0; foreach ($part in $Time -split ':') { $all = $all * 60 + [int]$part }; $all }

function Get-PlayingTime { # in seconds, from the controls at the bottom
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  $frame = [Desk]::FrameOf($MainWindow)
  [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + 200)); [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + 220))
  $text = Wait-For 'the time' { Find-All '' 'Text' $MainWindow | Where-Object { $_.Current.Name -match '^(\d+:)?\d+:\d\d$' -and $_.Current.AutomationId -ne 'PreviewTime' -and $_.Current.BoundingRectangle.Y -gt $frame.Bottom - 120 } |
      Sort-Object { $_.Current.BoundingRectangle.X } | Select-Object -First 1 } 10
  Get-Seconds $text.Current.Name
}

function Step-Forward([int]$Times) { # by the arrow, as a viewer does; the film has few whole pictures, so each step is long
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  foreach ($turn in 1..$Times) { Send-Key 'Right'; Start-Sleep -Milliseconds 250 }
  Start-Sleep -Seconds 2
}

function Assert-Waits($Before) {
  $now = Get-Waiting
  Write-Line "  before: $($Before.All)"
  Write-Line "  now:    $($now.All)"
  Assert ($now.All -eq $Before.All) 'It is not as it was.'
}

# The player was closed in a YouTube video with one more in its queue, and is started again.
function Start-InWaitingVideo([FakeServer]$Server, [int]$Forward = 0) {
  $name = 'The page of uicheck0001'
  New-Profile
  Save-YouTubeSignIn
  Set-YouTubeAnswers $Server
  $Server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
  Save-YtDlp $Server.Port 300
  Start-Player
  $window = Open-Other 'YouTube'
  Open-Feed 'Subscriptions' $window
  Press (Find-Video 'Fog over the harbour' $window)
  Wait-For 'the video' { Find-All $name 'Text' $MainWindow } 20 | Out-Null
  Press (Get-Inside (Find-Video 'Marram' $window) 'Video and channel options' 'Button')
  Press (Find 'Add to Up Next' 'MenuItem')
  Start-Sleep -Seconds 7
  if ($Forward) { Close-Window $window; Step-Forward $Forward }
  Stop-Player
  Start-Player
  Set-Size $MainWindow 1280 800
  $script:Before = Get-Waiting
  Assert ($Before.All -match '^\d+:\d\d The page of uicheck0001 Play \| The page of uicheck0001 / YouTube video$' -and $Before.Place -gt 0) "It begins with: $($Before.All)."
}

function Start-Waiting { # Play on the bar, until it plays
  Press (Find-All 'Play' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
  Wait-Gone 'You stopped in a YouTube video' 'Text' 10
  Start-Sleep -Seconds 4
}

# A private session puts the video that waits away whole, and gives it back when nothing of the session is open (#1313).
Scenario 'youtube-returns-private' {
  if (-not $StandIn) { Skip 'the video that waits, across a private session' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $heading = 'You stopped in a YouTube video'
  $name = 'The page of uicheck0001'
  $said = { param([string]$Id) (Find-Id $Id $MainWindow).Current.Name }
  try {
    Step 'a file that was opened in a private session is closed after it' {
      Start-InWaitingVideo $server
      Switch-Private
      Find 'Private session on*' 'Text' $MainWindow -Seconds 2 | Out-Null
      Save-Picture 'the video waits in a private session' $MainWindow
      Press (Find "$($Films[1])*" 'Button' $MainWindow)
      Wait-Gone $heading 'Text' 10
      Start-Sleep -Seconds 3
      Save-Picture 'the file in the private session' $MainWindow
      Switch-Private -Playing
      Find 'Private session off' 'Text' $MainWindow -Seconds 2 | Out-Null
      Assert (-not (Test-Shown $heading 'Text' $MainWindow)) 'The file was closed with the session.'
      Save-Picture 'the file after the private session' $MainWindow
      Send-Key 'X'
      Assert-Waits $Before
      Save-Picture 'the video waits again' $MainWindow
      $script:Kept = $Before
    }
    Step 'it waits after the next start too' {
      Assert $Kept 'The step before has not come so far.'
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Assert-Waits $Kept
    }
    Step 'a video that a private session has added under a song goes with the session' {
      $script:Kept = $null
      Start-InWaitingVideo $server
      $music = Open-Other 'Music'
      Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
      (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
      Press (Find 'Play First Light' 'Button' $music)
      Wait-Gone $heading 'Text' 15
      Start-Sleep -Seconds 1
      Close-Window $music
      Switch-Private -Playing
      Find 'Private session on*' 'Text' $MainWindow -Seconds 2 | Out-Null
      [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300
      Press (Find 'Home' 'Button' $MainWindow)
      (Find 'A walk by the sea*' 'Button' $MainWindow).SetFocus()
      Send-Key 'Menu'
      Press (Find 'Play Next' 'MenuItem')
      $told = Find '*A walk by the sea*play*' 'Text' $MainWindow -Seconds 4
      Write-Line "  '$($told.Current.Name)'"
      Save-Picture 'a video is added in the private session' $MainWindow
      Switch-Private
      Find 'Private session off' 'Text' $MainWindow -Seconds 2 | Out-Null
      Save-Picture 'the song after the private session' $MainWindow
      Press (Find-Id 'ParkedButton' $MainWindow)
      Assert-Waits $Before
      Save-Picture 'back to the video, without the one that was added' $MainWindow
      $script:Kept = $Before
    }
    Step 'and it stays away after the next start' {
      Assert $Kept 'The step before has not come so far.'
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Assert-Waits $Kept
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

# The video that waited is played on after the private session, or opened by its card while a file of the session is
# still open (#1313).
Scenario 'youtube-returns-later' {
  if (-not $StandIn) { Skip 'the video that waited is played after a private session' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $name = 'The page of uicheck0001'
  $near = {
    param([string]$What, [int]$Is, [int]$Expected, [int]$Later = 6)
    Write-Line "  ${What}: $Is s, expected $Expected s"
    Assert ($Is -ge $Expected - 3 -and $Is -le $Expected + $Later) "$What is $Is s and not $Expected s."
  }
  $playOn = { # begun in the private session, and gone on with after it
    Start-InWaitingVideo $server
    Switch-Private
    Start-Waiting
    Write-Line "  in the private session it plays at $(Get-PlayingTime) s"
    Switch-Private -Playing
    Find 'Private session off' 'Text' $MainWindow -Seconds 2 | Out-Null
    Step-Forward 4
    Start-Sleep -Seconds 11 # History is written every ten
    $script:Reached = Get-PlayingTime
    Write-Line "  it waited at $($Before.Place) s, and was played to $Reached s after the private session"
    Assert ($Reached -gt $Before.Place + 50) 'It has not moved.'
  }
  try {
    Step 'played on after the private session and closed, it waits at the new place' {
      $script:Reached = $null
      & $playOn
      Save-Picture 'it plays on after the private session' $MainWindow
      Send-Key 'X'
      $now = Get-Waiting
      Save-Picture 'it was closed at a later place' $MainWindow
      Write-Line "  $($now.All)"
      Assert ($now.Rows -eq $Before.Rows) 'The queue has changed.'
      & $near 'the place' $now.Place $Reached
    }
    Step 'the next start has the new place too' {
      Assert $Reached 'The step before has not come so far.'
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      $now = Get-Waiting
      Write-Line "  $($now.All)"
      Assert ($now.Rows -eq $Before.Rows) 'The queue has changed.'
      & $near 'the place' $now.Place $Reached
    }
    Step 'Play begins at the new place' {
      Assert $Reached 'The step before has not come so far.'
      Start-Waiting
      $at = Get-PlayingTime
      Save-Picture 'Play from the new place' $MainWindow
      & $near 'it plays at' $at $Reached 12
    }
    Step 'played on after the private session, and the player is closed in it' {
      $script:Reached = $null
      & $playOn
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      $now = Get-Waiting
      Write-Line "  $($now.All)"
      Assert ($now.Rows -eq $Before.Rows) 'The queue has changed.'
      & $near 'the place' $now.Place $Reached
    }
    foreach ($from in 'its card on Home', 'its row in History') {
      Step "$from opens it with its queue while a file of the private session is open" {
        $script:Opened = $false
        Start-InWaitingVideo $server -Forward 4
        Switch-Private
        Press (Find "$($Films[1])*" 'Button' $MainWindow)
        Wait-Gone 'You stopped in a YouTube video' 'Text' 10
        Start-Sleep -Seconds 3
        Switch-Private -Playing
        Find 'Private session off' 'Text' $MainWindow -Seconds 2 | Out-Null
        [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300
        Press (Find 'Home' 'Button' $MainWindow)
        Start-Sleep -Seconds 1
        if ($from -like '*History') {
          Press (Find 'History' 'Button' $MainWindow)
          Press (Find 'Show as list' 'Button' $MainWindow)
          Find "More, $name" 'Button' $MainWindow | Out-Null
          Start-Sleep -Milliseconds 700
          Save-Picture 'History, with a file of the private session' $MainWindow
          Click (Find-All $name 'Text' $MainWindow | Where-Object { -not $_.Current.IsOffscreen } | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -First 1)
        } else {
          Save-Picture 'Home, with a file of the private session' $MainWindow
          $card = Wait-For 'the card of the video' { Find-All "*$name*" 'Button' $MainWindow | Where-Object { $_.Current.Name -notlike 'More actions*' } | Select-Object -First 1 } 5
          Write-Line "  the card is '$($card.Current.Name)'"
          Press $card
        }
        Start-Sleep -Seconds 6
        $at = Get-PlayingTime
        $script:Opened = $true
        $rows = (Open-UpNext) ? (@(Get-UpNext) -join ' / ') : '(it has no Up Next)'
        Save-Picture "the video was opened by $from" $MainWindow
        Write-Line "  before: $($Before.All)"
        Write-Line "  now:    at $at s | $rows"
        Assert ($rows -eq $Before.Rows) 'Its queue is gone.'
        & $near 'it plays at' $at $Before.Place 14
      }
      Step "$from, and the next start has its queue too" {
        Assert $Opened 'The step before has not come so far.'
        Stop-Player
        Start-Player
        Set-Size $MainWindow 1280 800
        Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
        Save-Picture "the start after $from" $MainWindow
        $button = Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'WaitingUpNextButton' }
        Assert $button 'The video waits alone, without a queue.'
        $now = Get-Waiting
        Write-Line "  $($now.All)"
        Assert ($now.Rows -eq $Before.Rows) 'The queue has changed.'
      }
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

# A song never replaces a video that waits, also after a private session whose file is still open (#1313).
Scenario 'youtube-returns-song' {
  if (-not $StandIn) { Skip 'a song after a private session' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $heading = 'You stopped in a YouTube video'
  try {
    Step 'a song after a private session plays over the video that waited' {
      $script:Kept = $null
      Start-InWaitingVideo $server
      Switch-Private
      Press (Find "$($Films[1])*" 'Button' $MainWindow)
      Wait-Gone $heading 'Text' 10
      Start-Sleep -Seconds 3
      Switch-Private -Playing
      Find 'Private session off' 'Text' $MainWindow -Seconds 2 | Out-Null
      [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300
      Press (Find 'Home' 'Button' $MainWindow)
      $music = Open-Other 'Music'
      Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
      (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
      Press (Find 'Play First Light' 'Button' $music)
      Start-Sleep -Seconds 3
      Close-Window $music
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      if (-not (Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ParkedButton' })) {
        [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300
        Press (Find 'Home' 'Button' $MainWindow)
      }
      $back = Find-Id 'ParkedButton' $MainWindow
      Save-Picture 'a song over the video that waited' $MainWindow
      Write-Line "  '$($back.Current.Name)'"
      Press $back
      Assert-Waits $Before
      Save-Picture 'back from the song' $MainWindow
      $script:Kept = $Before
    }
    Step 'the next start has the same queue' {
      Assert $Kept 'The step before has not come so far.'
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Assert-Waits $Kept
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

Scenario 'save-video-chapters' {
  if (-not $StandIn) { Skip 'the progress of Save Video' $NoStandIn; return }
  $folder = [Environment]::GetFolderPath('MyDocuments') # where the dialog of Windows begins
  $target = Join-Path $folder 'A walk by the sea.mkv'
  $files = { @(Get-ChildItem $folder -Force | ForEach-Object Name) }
  $before = (& $files) -join '|'
  $part = { param([string]$Id) $UIA::FromHandle($MainWindow).FindFirst($Descendants, [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)) }
  $env:OKP_UI_CHECK_YOUTUBE = 'http://127.0.0.1:1'
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      foreach ($cancel in $true, $false) {
        if (Test-Path $target) { Remove-Item $target }
        New-Profile -Theme $look.Theme
        Save-YtDlp 1 300
        Start-Player
        Set-Size $MainWindow $look.Width $look.Height
        Step "${where}: $($cancel ? 'Cancel while the chapters are written leaves no file' : 'the steps of a save fit and do not jump')" {
          Open-ByRightClick (Find 'A walk by the sea*' 'Button' $MainWindow)
          Press (Find 'Save Video…' 'MenuItem')
          $dialog = Wait-For 'the dialog of Windows' { [Desk]::WindowsOf($Player.Id) | Where-Object { [Desk]::ClassOf($_) -eq '#32770' } | Select-Object -First 1 } 20
          Start-Sleep -Seconds 1
          [Desk]::PostMessage((Find-Id '1' $dialog).Current.NativeWindowHandle, 0xF5, 0, 0) | Out-Null
          $seen = [ordered]@{}; $shots = @{}
          $until = [DateTime]::UtcNow.AddSeconds(50)
          while ([DateTime]::UtcNow -lt $until) {
            $stage = & $part 'StageText'
            $bar = & $part 'Meter'
            if (-not $stage -or -not $bar) { if ($seen.Count) { break }; Start-Sleep -Milliseconds 50; continue }
            try { $text = $stage.Current.Name; $box = $stage.Current.BoundingRectangle; $meter = $bar.Current.BoundingRectangle }
            catch { if ($seen.Count) { break }; continue }
            $kind = $text -replace '\d+(\.\d+)?', '#'
            if (-not $seen.Contains($kind)) { $seen[$kind] = @() }
            $seen[$kind] += [pscustomobject]@{ Text = $text; Left = $box.Left; Height = $box.Height; Right = $box.Right; MeterLeft = $meter.Left; MeterTop = $meter.Top; MeterWidth = $meter.Width }
            if (-not $shots[$kind]) { $shots[$kind] = 1; Save-Picture "$where, $($kind -replace '[#%…]', '')" $MainWindow }
            if ($cancel -and $text -match '^Saving with chapters… \d') {
              Write-Line "  while it runs: $((& $files | Where-Object { $_ -notin ($before -split '\|') }) -join ', ')"
              Press (Find 'Cancel saving the video' 'Button' $MainWindow)
              break
            }
          }
          foreach ($kind in $seen.Keys) {
            $all = $seen[$kind]
            Write-Line "  '$kind' x $($all.Count): $(@($all.Height | Sort-Object -Unique) -join '/') high, the bar $(@($all.MeterWidth | Sort-Object -Unique) -join '/') wide at $(@($all | ForEach-Object { "$($_.MeterLeft),$($_.MeterTop)" } | Sort-Object -Unique) -join ' ')"
          }
          Assert (@($seen.Keys) -like 'Looking for chapters*') 'It never looked for chapters.'
          Assert (@($seen.Keys) -like 'Saving with chapters*#*') 'It never told how far the chapters are.'
          if ($cancel) {
            Wait-For 'the files to go' { ((& $files) -join '|') -eq $before } 10 | Out-Null
            Wait-Gone 'Cancel saving the video' 'Button'
            Save-Picture "$where, after Cancel" $MainWindow
            return
          }
          Find 'Show in Explorer' 'Button' $MainWindow -Seconds 30 | Out-Null
          Save-Picture "$where, saved" $MainWindow
          $new = @(& $files | Where-Object { $_ -notin ($before -split '\|') })
          Assert (($new -join '|') -eq 'A walk by the sea.mkv') "New in the folder: $($new -join ', ')."
          $says = & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -i $target 2>&1 | Out-String
          Assert ($says -match 'The second half') 'The file has no chapters.'
          $running = @($seen.Values | ForEach-Object { $_ } | Where-Object { $_.MeterWidth -gt 0 })
          foreach ($what in 'MeterLeft', 'MeterTop', 'MeterWidth', 'Height') {
            $values = @($running.$what | ForEach-Object { [Math]::Round($_) } | Sort-Object -Unique)
            Assert ($values[-1] - $values[0] -le 2) "The card jumps: $what is $($values -join ', ')."
          }
          $frame = [Desk]::FrameOf($MainWindow)
          Assert (@($running | Where-Object { $_.Right -gt $frame.Right - 8 }).Count -eq 0) 'A line goes over the edge.'
        }
        Stop-Player
      }
    }
  } finally { $env:OKP_UI_CHECK_YOUTUBE = $null; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore }
}

Scenario 'lyrics' {
  New-Profile
  Start-Player
  $engine = Get-Engine
  if ($engine -ne 'ready') {
    Skip 'the lyrics of a song and Stage' $engine
    Skip 'the names of Lyrics and Close lyrics' "They are there only while a song plays. $engine"
    Skip 'a song parks the film, and the film comes back' $engine
  }
}

# What was open in a private session stays out of History when the session is over, until the viewer opens it again (#1620).
function Open-InPlayer([string[]]$Arguments, [string]$Title) { # as Explorer does it: the player that runs gets it
  $start = [Diagnostics.ProcessStartInfo]::new($App)
  foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
  $start.UseShellExecute = $false
  Assert ([Diagnostics.Process]::Start($start).WaitForExit(20000)) 'The second start did not end.'
  Find "$Title*" 'Text' $MainWindow -Seconds 20 | Out-Null
  Start-Sleep -Seconds 3
}
function Switch-PrivateTo([bool]$On, [switch]$Playing) {
  Switch-Private -Playing:$Playing
  Find ($On ? 'Private session on*' : 'Private session off') 'Text' $MainWindow -Seconds 3 | Out-Null
}
function Close-Media {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Send-Key 'X'
  Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null
  Start-Sleep -Milliseconds 700
}
# The files of the profile that name it.
function Get-Traces([string]$Text) {
  @(Get-ChildItem $Profiles -Recurse -File | Where-Object { [IO.File]::ReadAllText($_.FullName).Contains($Text) } | ForEach-Object Name | Sort-Object)
}
# On Home, in the files, and once more after the next start.
function Assert-NoTrace([string[]]$Names, [string]$When) {
  foreach ($look in $When, 'after the next start') {
    if ($look -ne $When) { Stop-Player; Start-Player; Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null }
    foreach ($name in $Names) {
      $left = Get-Traces $name
      Assert (-not $left) "${look}: '$name' is in $($left -join ', ')."
      Assert (-not (Test-Shown "*$name*" '' $MainWindow)) "${look}: Home shows '$name'."
    }
    Save-Picture "Home $look" $MainWindow
  }
}
function Get-Place([string]$Path) { $entry = (Read-History)[$Path]; $entry ? $entry.Position : $null }
function Open-ChaptersTab {
  $frame = [Desk]::FrameOf($MainWindow)
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int](($frame.Top + $frame.Bottom) / 2)); Start-Sleep -Milliseconds 300
  Press (Find-Id 'ChaptersButton' $MainWindow)
  Start-Sleep -Milliseconds 700
  if (-not (Test-Shown 'Bookmark here' 'Button' $MainWindow)) { Click (Find 'Chapters' 'Text' $MainWindow) }
  Find 'Bookmark here' 'Button' $MainWindow
}
function Start-WithOneFilm { # so that a film that comes into History is seen
  New-Profile
  $all = Read-History
  @{ (Get-FilmPath $Films[0]) = $all[(Get-FilmPath $Films[0])] } | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'history.json')
  Start-Player
  Set-Size $MainWindow 1280 800
}

# A chapter of the viewer in a private session: its name is new text, and stays as it was.
Scenario 'chapter-rename' {
  if (-not $StandIn) { Skip 'the name of a chapter in a private session' $NoStandIn; return }
  New-Profile
  $film = Get-FilmPath $Films[0]
  $file = Join-Path $Profiles 'history.json'
  $history = Read-History
  $history[$film].UserChapters = @(@{ Time = 60; Title = 'The harbour wall' })
  $history | ConvertTo-Json -Depth 5 | Set-Content $file
  Start-Player @($film)
  Set-Size $MainWindow 1280 800
  Start-Sleep -Seconds 2
  $rename = {
    param([string]$To)
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    $frame = [Desk]::FrameOf($MainWindow)
    [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int](($frame.Top + $frame.Bottom) / 2)); Start-Sleep -Milliseconds 300
    if (-not (Test-Shown 'The harbour wall' 'Text' $MainWindow)) {
      Press (Find-Id 'ChaptersButton' $MainWindow)
      Start-Sleep -Milliseconds 700
    }
    $row = Find 'The harbour wall' 'Text' $MainWindow
    $entry = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($row)
    $buttons = @($entry.FindAll($Descendants, [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::Button)) |
        Sort-Object { $_.Current.BoundingRectangle.X })
    Assert ($buttons.Count -eq 2) "The row has $($buttons.Count) buttons." # Rename, Delete
    Press $buttons[0]
    Find 'Rename chapter' 'Text' $MainWindow | Out-Null
    $field = Wait-For 'the field with the name' { Find-All '' 'Edit' $MainWindow | Where-Object {
        $_.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current.Value -eq 'The harbour wall' } | Select-Object -First 1 } 5
    $field.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($To)
    Press (Find 'Save' 'Button' $MainWindow)
  }
  Step 'a private session renames no chapter, and says so' {
    Switch-Private -Playing
    Find 'Private session on*' 'Text' $MainWindow -Seconds 2 | Out-Null
    & $rename 'A secret name'
    Find 'Private session — chapter not renamed' 'Text' $MainWindow -Seconds 3 | Out-Null
    Save-Picture 'a chapter in a private session' $MainWindow
    Find 'The harbour wall' 'Text' $MainWindow | Out-Null
    Assert (-not (Test-Shown 'A secret name' 'Text' $MainWindow)) 'The new name is shown.'
    Assert ((Get-Content $file -Raw) -notmatch 'A secret name') 'The new name was written down.'
  }
  Step 'after the private session the name is the old one, and can be changed once the film is opened again' {
    Press (Find-Id 'ChaptersButton' $MainWindow) # a click beside the open panel would only close it
    Start-Sleep -Milliseconds 700
    Switch-Private -Playing
    Find 'Private session off' 'Text' $MainWindow -Seconds 2 | Out-Null
    & $rename 'Another name'
    Find 'Open since the private session — reopen the file to rename chapters' 'Text' $MainWindow -Seconds 3 | Out-Null
    Find 'The harbour wall' 'Text' $MainWindow | Out-Null
    Press (Find-Id 'ChaptersButton' $MainWindow)
    Close-Media
    Open-InPlayer @($film) $Films[0]
    & $rename 'The old lighthouse'
    Find 'The old lighthouse' 'Text' $MainWindow | Out-Null
    Save-Picture 'a chapter after the private session' $MainWindow
    Wait-For 'the name to be saved' { (Read-History)[$film].UserChapters[0].Title -eq 'The old lighthouse' } 5 | Out-Null
    Assert ((Get-Content $file -Raw) -notmatch 'A secret name|Another name') 'A name that was refused was written down.'
  }
}

Scenario 'private-opens' {
  if (-not $StandIn) { Skip 'a film of a private session that is over' $NoStandIn; return }
  $private = 'Paper Boats'
  Step 'a film opened in a private session that ends first is not in History' {
    Start-WithOneFilm
    Switch-PrivateTo $true
    Open-InPlayer @(Get-FilmPath $private) $private
    Step-Forward 2
    Switch-PrivateTo $false -Playing
    Step-Forward 2
    Write-Line "  after the session it plays at $(Get-PlayingTime) s"
    Save-Picture 'the film after the private session' $MainWindow
    Close-Media
    Assert-NoTrace $private 'after it was closed'
  }
  Step 'opened again without a private session, its place is kept' {
    Open-InPlayer @(Get-FilmPath $private) $private
    Step-Forward 2
    $time = Get-PlayingTime
    Close-Media
    $place = Get-Place (Get-FilmPath $private)
    Write-Line "  closed at $time s, kept $place"
    Assert ($null -ne $place -and $place -ge $time - 2 -and $place -le $time + 15) "It keeps $place, and was closed at $time s."
    Assert (Test-Shown "*$private*" '' $MainWindow) 'Home does not show it.'
  }
  Step 'the next film of a folder of the session is not in History either' {
    Start-WithOneFilm
    Switch-PrivateTo $true
    Open-InPlayer @('--resume', '570', (Get-FilmPath 'Blue Hour')) 'Blue Hour'
    Switch-PrivateTo $false -Playing
    Find 'Copper Sky*' 'Text' $MainWindow -Seconds 50 | Out-Null # the first has ended
    Start-Sleep -Seconds 3
    Step-Forward 2
    Save-Picture 'the next film of the folder' $MainWindow
    Close-Media
    Assert-NoTrace 'Blue Hour', 'Copper Sky' 'after the folder'
  }
  Step 'nor are the next ones of a playlist of the session' {
    Start-WithOneFilm
    $list = Join-Path $Media 'evening.m3u'
    '#EXTM3U', (Get-FilmPath 'Paper Boats'), (Get-FilmPath 'Night Ferry'), (Get-FilmPath 'Signal Hill') | Set-Content $list
    Switch-PrivateTo $true
    Open-InPlayer @($list) 'Paper Boats'
    Switch-PrivateTo $false -Playing
    foreach ($next in 'Night Ferry', 'Signal Hill') {
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find "$next*" 'Text' $MainWindow -Seconds 15 | Out-Null
      Start-Sleep -Seconds 3
      Step-Forward 1
    }
    Close-Media
    Assert-NoTrace 'Paper Boats', 'Night Ferry', 'Signal Hill' 'after the playlist'
  }
  Step 'Next after the session keeps the second film of the folder out, and a third one from Explorer is kept' {
    Start-WithOneFilm
    Switch-PrivateTo $true
    Open-InPlayer @(Get-FilmPath 'Blue Hour') 'Blue Hour'
    Switch-PrivateTo $false -Playing
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Copper Sky*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    Step-Forward 1
    Open-InPlayer @(Get-FilmPath 'Night Ferry') 'Night Ferry'
    Step-Forward 1
    Close-Media
    Assert (Get-Place (Get-FilmPath 'Night Ferry')) 'The third film has no place in History.'
    foreach ($name in 'Blue Hour', 'Copper Sky') { Assert ($null -eq (Get-Place (Get-FilmPath $name))) "'$name' is in History." }
    Save-Picture 'Home with the third film alone' $MainWindow
    foreach ($name in 'Blue Hour', 'Copper Sky') { Assert (-not (Test-Shown "*$name*" '' $MainWindow)) "Home shows '$name'." }
  }
  Step 'a film chosen after the session begins a queue that is kept' {
    Open-InPlayer @(Get-FilmPath 'Copper Sky') 'Copper Sky'
    Step-Forward 1
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Glass Mountain*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    Step-Forward 1
    Close-Media
    foreach ($name in 'Copper Sky', 'Glass Mountain') { Assert (Get-Place (Get-FilmPath $name)) "'$name' has no place in History." }
  }
  Step 'a path that was pasted in the session is not in History after it' {
    Start-WithOneFilm
    Switch-PrivateTo $true
    Set-Clipboard (Get-FilmPath $private)
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'Ctrl+V'
    Find "$private*" 'Text' $MainWindow -Seconds 20 | Out-Null
    Start-Sleep -Seconds 3
    Switch-PrivateTo $false -Playing
    Step-Forward 2
    Close-Media
    Assert-NoTrace $private 'after the pasted film'
  }
  Step 'a film that played before the session keeps the place it had, until it is opened again' {
    Start-WithOneFilm
    $film = Get-FilmPath 'Signal Hill'
    Open-InPlayer @($film) 'Signal Hill'
    Step-Forward 2
    Wait-For 'its place to be saved' { (Get-Place $film) -gt 30 } 30 | Out-Null
    Switch-PrivateTo $true -Playing
    Start-Sleep -Seconds 1
    $before = Get-Place $film
    Step-Forward 2
    Switch-PrivateTo $false -Playing
    Step-Forward 2
    $time = Get-PlayingTime
    Start-Sleep -Seconds 12 # longer than between two saves
    Close-Media
    $after = Get-Place $film
    Write-Line "  the place $before, played on to $time s, after it $after"
    Assert ($time -gt $before + 30) 'It was not played on.'
    Assert ($after -eq $before) "The place was $before, and is $after."
    Open-InPlayer @($film) 'Signal Hill'
    $again = Get-PlayingTime
    Step-Forward 2
    Close-Media
    Write-Line "  opened again at $again s, then the place $(Get-Place $film)"
    Assert ($again -ge $before - 5 -and $again -le $before + 20) "It was opened again at $again s."
    Assert ((Get-Place $film) -gt $before + 30) 'Its place is not kept after it was opened again.'
  }
  Step 'a bookmark after the session is refused with its reason, and taken when the film is opened again' {
    Start-WithOneFilm
    $film = Get-FilmPath $private
    Switch-PrivateTo $true
    Open-InPlayer @($film) $private
    Switch-PrivateTo $false -Playing
    Press (Open-ChaptersTab)
    Find 'Open since the private session — reopen the file to save bookmarks' 'Text' $MainWindow -Seconds 3 | Out-Null
    Save-Picture 'a bookmark after the private session' $MainWindow
    Press (Find 'Add chapter here' 'Button' $MainWindow)
    Find 'Open since the private session — reopen the file to save chapters' 'Text' $MainWindow -Seconds 3 | Out-Null
    Press (Find-Id 'ChaptersButton' $MainWindow)
    Close-Media
    Assert (-not (Get-Traces $private)) "It is in $((Get-Traces $private) -join ', ')."
    Open-InPlayer @($film) $private
    Press (Open-ChaptersTab)
    Find 'Bookmark added at *' 'Text' $MainWindow -Seconds 3 | Out-Null
    Press (Find-Id 'ChaptersButton' $MainWindow)
    Close-Media
    Assert (@((Read-History)[$film].Bookmarks).Count -eq 1) 'The bookmark is not in History.'
  }
}

Scenario 'private-opens-youtube' {
  if (-not $StandIn) { Skip 'a YouTube video of a private session that is over' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $id = 'uicheck0002'; $name = "The page of $id"
  $address = "https://www.youtube.com/watch?v=$id"
  $script:OwnYtDlp = ''
  $marked = { # whether Subscriptions has a bar of what was watched for it
    $window = Open-Other 'YouTube'
    Open-Feed 'Subscriptions' $window
    $video = Find-Video 'How a tide clock' $window
    Start-Sleep -Seconds 1
    # The bar is there at nothing too.
    $bar = $video.FindFirst($Descendants, [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::ProgressBar))
    $percent = $bar ? $bar.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).Current.Value : 0
    Write-Line "  $($args[0]): watched $percent %"
    $script:HasBar = $percent -gt 0
    Save-Picture "Subscriptions, $($args[0])" $window
    Close-Window $window
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  }
  try {
    Step 'a YouTube video opened in a private session that ends first is in no list' {
      New-Profile
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
      Save-YtDlp $server.Port 300
      Start-Player
      Set-Size $MainWindow 1280 800
      & $marked 'before'
      Assert (-not $HasBar) 'It has a bar to begin with.'
      $before = (Get-Traces $id) -join ', '
      Switch-PrivateTo $true
      Open-InPlayer @($address) $name
      Step-Forward 2
      Switch-PrivateTo $false -Playing
      Step-Forward 2
      Write-Line "  after the session it plays at $(Get-PlayingTime) s; before it named in: '$before'"
      Save-Picture 'the video after the private session' $MainWindow
      Close-Media
      foreach ($look in 'after it was closed', 'after the next start') {
        if ($look -ne 'after it was closed') { Stop-Player; Start-Player; Set-Size $MainWindow 1280 800; Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null }
        $now = (Get-Traces $id) -join ', '
        Assert ($now -eq $before) "${look}: it is in $now, and was in '$before'."
        Assert (-not (Read-History).ContainsKey($address)) "${look}: it is in History."
        Assert (-not (Test-Shown "*$name*" '' $MainWindow)) "${look}: Home shows it."
        & $marked $look
        Assert (-not $HasBar) "${look}: YouTube shows it as watched in part."
      }
    }
    Step 'opened again without a private session, it is in History and in the list of YouTube' {
      Open-InPlayer @($address) $name
      Step-Forward 2
      Start-Sleep -Seconds 2
      Close-Media
      Assert ((Get-Place $address) -gt 30) "Its place is $(Get-Place $address)."
      & $marked 'after it was opened again'
      Assert $HasBar 'YouTube does not show it as watched in part.'
    }
    # The sign-in window of this build gets made-up cookies by itself, and a page of YouTube that no network has given.
    Step 'a video of a playlist of the session is refused without an offer to sign in, and the playlist stays' {
      New-Profile
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
      Save-YtDlp $server.Port 300 -SignInFor $id
      # Only the copy that came with the player is ever given a sign-in, so the stand-in takes its place for this step.
      $own = (Get-ChildItem (Split-Path $App) -Recurse -Filter yt-dlp.exe | Select-Object -First 1).FullName
      Assert $own 'No yt-dlp came with the player.'
      if (-not (Test-Path "$own.kept")) { Move-Item $own "$own.kept" }
      $script:OwnYtDlp = $own
      foreach ($file in 'yt-dlp.exe', 'stand-in.txt') { Move-Item (Join-Path $LocalData "tools\$file") (Join-Path (Split-Path $own) $file) -Force }
      $list = Join-Path $Media 'with-a-video.m3u'
      '#EXTM3U', (Get-FilmPath 'Paper Boats'), $address, (Get-FilmPath 'Signal Hill') | Set-Content $list
      $env:OKP_UI_CHECK_SIGN_IN = '1'
      Start-Player
      $env:OKP_UI_CHECK_SIGN_IN = $null
      Set-Size $MainWindow 1280 800
      Switch-PrivateTo $true
      Open-InPlayer @($list) 'Paper Boats'
      Switch-PrivateTo $false -Playing
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find 'YouTube asks for a sign-in to play this video. It was chosen in a private session, which does not use yours, also when it is over.*' 'Text' $MainWindow -Seconds 20 | Out-Null
      Save-Picture 'the video of the session is refused' $MainWindow
      Assert (-not (Test-Shown 'Sign in to YouTube' 'Button' $MainWindow)) 'It offers to sign in.'
      # The button of the dialog, not that of the window above it.
      Press (Find-All 'Close' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
      Start-Sleep -Seconds 1
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find 'Signal Hill*' 'Text' $MainWindow -Seconds 15 | Out-Null
      Start-Sleep -Seconds 3
      Assert (Open-UpNext) 'There is no Up Next.'
      $rows = @(Get-UpNext) -join ' / '
      Write-Line "  Up Next: $rows"
      Save-Picture 'the playlist after the refusal' $MainWindow
      Assert ($rows -match 'Paper Boats' -and $rows -match 'Signal Hill') "Up Next is: $rows."
      Press (Find-Id 'ChaptersButton' $MainWindow)
      Close-Media
      Assert (-not (Read-History).ContainsKey($address)) 'The video is in History.'
      Assert (-not (Test-Path (Join-Path $LocalData 'youtube-account.bin'))) 'Somebody is signed in.'
    }
    Step 'opened again by its link, the sign-in is offered, and the video plays with it' {
      Open-InPlayer @($address) 'Sign in to YouTube to play this video'
      Save-Picture 'the video asks for a sign-in' $MainWindow
      Press (Find 'Sign in to YouTube' 'Button' $MainWindow)
      Find $name 'Text' $MainWindow -Seconds 40 | Out-Null
      Start-Sleep -Seconds 3
      Assert (Test-Path (Join-Path $LocalData 'youtube-account.bin')) 'Nobody is signed in.'
      Step-Forward 2
      Close-Media
      Assert ((Get-Place $address) -gt 30) "Its place is $(Get-Place $address)."
    }
    Step 'a playlist opened after the session comes to it: after the sign-in it plays and is in History' {
      Assert $OwnYtDlp 'There is no stand-in for yt-dlp.'
      New-Profile
      $env:OKP_UI_CHECK_SIGN_IN = '1'
      Start-Player
      $env:OKP_UI_CHECK_SIGN_IN = $null
      Set-Size $MainWindow 1280 800
      Switch-PrivateTo $true
      Open-InPlayer @($address) 'YouTube plays this video only for a signed-in account. A private session does not use'
      Press (Find-All 'Close' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
      Start-Sleep -Seconds 1
      Switch-PrivateTo $false
      # The playlist comes to it by itself, at the end of a short film. A key would make it the choice of the viewer.
      $short = Join-Path $Media 'Films\Short crossing.mkv'
      & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -loglevel error -y -i (Get-FilmPath 'Paper Boats') -map 0:v -map 0:a:0 -t 8 -c copy $short
      Assert ($LASTEXITCODE -eq 0) 'The short film was not made.'
      $list = Join-Path $Media 'comes-to-a-video.m3u'
      '#EXTM3U', $short, $address | Set-Content $list
      Open-InPlayer @($list) 'Short crossing'
      $button = Find 'Sign in to YouTube' 'Button' $MainWindow -Seconds 30
      Save-Picture 'the playlist asks for a sign-in' $MainWindow
      Press $button
      Find $name 'Text' $MainWindow -Seconds 40 | Out-Null
      Start-Sleep -Seconds 3
      Step-Forward 2
      Save-Picture 'the video plays after the sign-in' $MainWindow
      Close-Media
      Assert ((Get-Place $address) -gt 30) "Its place in History is '$(Get-Place $address)'."
    }
  } finally {
    $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null
    if ($OwnYtDlp) {
      Stop-Player
      Move-Item "$OwnYtDlp.kept" $OwnYtDlp -Force
      Remove-Item (Join-Path (Split-Path $OwnYtDlp) 'stand-in.txt') -ErrorAction Ignore
    }
  }
}

# What the media panel of Windows and the lock screen say. It is read, and its buttons are pressed, by the interface that
# Windows has for this. PowerShell 7 cannot reach that, so a Windows PowerShell runs beside it for as long as it takes.
$PanelReader = @'
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' } | Select-Object -First 1
function Await($Operation, [type]$Type) { $task = $asTask.MakeGenericMethod($Type).Invoke($null, @($Operation)); if (-not $task.Wait(8000)) { throw 'Windows does not answer.' }; $task.Result }
$null = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType = WindowsRuntime]
foreach ($name in 'IRandomAccessStreamWithContentType', 'IRandomAccessStreamReference', 'IRandomAccessStream') { $null = [type]"Windows.Storage.Streams.$name, Windows.Storage.Streams, ContentType = WindowsRuntime" }
$manager = Await ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager]::RequestAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager])
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $answer = @{ Error = '' }
  try {
    $words = $line -split ' '
    $session = @($manager.GetSessions()) | Where-Object { $_.SourceAppUserModelId -like '*OkPlayer*' -or $_.SourceAppUserModelId -like '*OK*Player*' } | Select-Object -First 1
    if (-not $session) { $answer.Error = "no session of the player; there are: $(@($manager.GetSessions() | ForEach-Object { $_.SourceAppUserModelId }) -join ', ')" }
    else {
      switch ($words[0]) {
        'pause' { $answer.Taken = Await ($session.TryPauseAsync()) ([bool]) }
        'play' { $answer.Taken = Await ($session.TryPlayAsync()) ([bool]) }
        'next' { $answer.Taken = Await ($session.TrySkipNextAsync()) ([bool]) }
        'seek' { $answer.Taken = Await ($session.TryChangePlaybackPositionAsync([long]$words[1] * 10000000)) ([bool]) }
      }
      $media = Await ($session.TryGetMediaPropertiesAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties])
      $answer.Title = $media.Title; $answer.Artist = $media.Artist; $answer.Subtitle = $media.Subtitle
      $answer.AlbumArtist = $media.AlbumArtist; $answer.Album = $media.AlbumTitle; $answer.Picture = 0
      if ($null -ne $media.Thumbnail) { # its members are reached by the interfaces alone
        $opening = [Windows.Storage.Streams.IRandomAccessStreamReference].GetMethod('OpenReadAsync').Invoke($media.Thumbnail, @())
        $stream = Await $opening ([Windows.Storage.Streams.IRandomAccessStreamWithContentType])
        $answer.Picture = [Math]::Max(1, [long][Windows.Storage.Streams.IRandomAccessStream].GetProperty('Size').GetValue($stream)) # 1: a picture of no size
      }
      $answer.Status = "$($session.GetPlaybackInfo().PlaybackStatus)"
      $answer.App = $session.SourceAppUserModelId
    }
  } catch { $answer.Error = "$($_.Exception.Message)" }
  [Console]::Out.WriteLine(($answer | ConvertTo-Json -Compress)); [Console]::Out.Flush()
}
'@
function Start-PanelReader {
  $file = Join-Path $env:TEMP 'ui-check-panel.ps1'
  Set-Content $file $PanelReader -Encoding utf8BOM
  $start = [Diagnostics.ProcessStartInfo]::new('powershell.exe', "-NoProfile -MTA -ExecutionPolicy Bypass -File `"$file`"")
  $start.UseShellExecute = $false; $start.CreateNoWindow = $true
  $start.RedirectStandardInput = $start.RedirectStandardOutput = $true
  $start.StandardOutputEncoding = [Text.Encoding]::UTF8
  $script:Panel = [Diagnostics.Process]::Start($start)
}
function Read-Panel([string]$Command = 'get') {
  $Panel.StandardInput.WriteLine($Command)
  $line = $Panel.StandardOutput.ReadLineAsync()
  if (-not $line.Wait(30000) -or $null -eq $line.Result) { throw 'The reader of the media panel does not answer.' }
  $line.Result | ConvertFrom-Json -AsHashtable
}
function Get-PanelText($Read) { $Read.Error ? "($($Read.Error))" : "'$($Read.Title)', '$($Read.Subtitle)', '$($Read.Artist)', '$($Read.AlbumArtist)', '$($Read.Album)', a picture of $($Read.Picture) bytes, $($Read.Status)" }
function Assert-Named([string]$Title, [string]$When) {
  $script:Read = $null
  try { Wait-For "the panel to say '$Title'" { $script:Read = Read-Panel; -not $script:Read.Error -and $script:Read.Title -like "$Title*" } 15 | Out-Null }
  finally { Write-Line "  ${When}: $(Get-PanelText $script:Read)" }
}
function Assert-Unnamed([string]$When, [double]$Seconds = 0) { # at once, and at every look for so long
  $until = [DateTime]::UtcNow.AddSeconds($Seconds); $looks = 0; $fresh = $false
  do {
    $read = Read-Panel; $looks++
    $text = Get-PanelText $read
    # Between two files the player has no panel, and nothing is named.
    if ($read.Error -like 'no session*' -and $looks -ge 40 -and -not $fresh) { # is it the player, or a reader that has lost it?
      $fresh = $true; $Panel.Kill(); Start-PanelReader
      Write-Line "  ${When}: no panel for $looks looks; a new reader says $(Get-PanelText (Read-Panel))"
      continue
    }
    if ($read.Error -like 'no session*' -and $looks -lt 40) { $until = [DateTime]::UtcNow.AddSeconds([Math]::Max($Seconds, 1)); Start-Sleep -Milliseconds 250; continue }
    Assert (-not $read.Error -and $read.Title -eq 'OK Player' -and -not "$($read.Subtitle)$($read.Artist)$($read.AlbumArtist)$($read.Album)" -and $read.Picture -eq 0) "${When}, at look ${looks}: the panel says $text."
    if ($Seconds) { Start-Sleep -Milliseconds 250 }
  } while ([DateTime]::UtcNow -lt $until)
  Write-Line "  ${When}: $text, $looks looks"
}
function Open-AtOnce([string]$Path, [string]$Title) { # no wait for more than its name
  $start = [Diagnostics.ProcessStartInfo]::new($App); $start.ArgumentList.Add($Path); $start.UseShellExecute = $false
  [Diagnostics.Process]::Start($start) | Out-Null
  Find "$Title*" 'Text' $MainWindow -Seconds 20 | Out-Null
}

Scenario 'media-panel' {
  if (-not $StandIn) { Skip 'the media panel of Windows' $NoStandIn; return }
  Start-PanelReader
  $song = Join-Path $Media 'Music\Evening Tide\01 First Light.mp3'
  try {
    foreach ($kind in @(
        @{ What = 'a film'; Path = (Get-FilmPath 'Blue Hour'); Title = 'Blue Hour'; Next = 'Copper Sky'; Named = 'Blue Hour'; Artist = '' },
        @{ What = 'a song'; Path = $song; Title = '*First Light'; Next = '*Slow Water'; Named = 'First Light'; Artist = 'The Harbor Trio' })) {
      $what = $kind.What
      Step "the panel names $what, and loses the name as soon as a private session begins" {
        Start-WithOneFilm
        Open-InPlayer @($kind.Path) $kind.Title
        Assert-Named $kind.Named 'before the session'
        if ($kind.Artist) { Assert ("$($Read.Artist)" -eq $kind.Artist) "The artist is '$($Read.Artist)'." }
        Wait-For 'a picture' { (Read-Panel).Picture -gt 0 } 20 | Out-Null
        Start-Sleep -Seconds 4 # its own, after the icon of the player
        Write-Line "  with its picture: $(Get-PanelText (Read-Panel))"
        Switch-Private -Playing
        Assert-Unnamed 'the session has begun'
        Save-Picture "$what in the private session" $MainWindow
      }
      Step "Pause, the place and Next of the panel work for $what in the session" {
        $paused = Read-Panel 'pause'
        Assert $paused.Taken 'Pause was not taken.'
        Start-Sleep -Seconds 1
        $stands = Get-PlayingTime; Start-Sleep -Seconds 2
        Assert ((Get-PlayingTime) -eq $stands) 'It plays on after Pause.'
        Read-Panel 'play' | Out-Null
        Start-Sleep -Seconds 3
        Assert ((Get-PlayingTime) -gt $stands) 'It does not play after Play.'
        $to = $kind.Artist ? 60 : 300
        $sought = Read-Panel "seek $to"
        Assert $sought.Taken 'The place was not taken.'
        Start-Sleep -Seconds 2
        $time = Get-PlayingTime
        Write-Line "  sent to $to s, it plays at $time s"
        Assert ($time -ge $to - 5 -and $time -le $to + 55) "It plays at $time s."
        Assert (Read-Panel 'next').Taken 'Next was not taken.'
        Find "$($kind.Next)*" 'Text' $MainWindow -Seconds 15 | Out-Null
        Assert-Unnamed 'after Next, in the session' 3
      }
      Step "after the session $what stays without a name, also the next one, until a file is opened again" {
        Switch-Private -Playing
        Find 'Private session off' 'Text' $MainWindow -Seconds 3 | Out-Null
        Assert-Unnamed 'the session is over' 3
        Assert (Read-Panel 'next').Taken 'Next was not taken.'
        Start-Sleep -Seconds 2
        Assert (-not (Test-Shown "$($kind.Next)*" 'Text' $MainWindow)) 'Next did not go on.'
        Assert-Unnamed 'after Next, after the session' 3
        Open-InPlayer @($kind.Path) $kind.Title
        Assert-Named $kind.Named 'opened again'
      }
      Step "a session that begins before the picture of $what is there leaves none" {
        Start-WithOneFilm
        Open-AtOnce $kind.Path $kind.Title
        Write-Line "  just opened: $(Get-PanelText (Read-Panel))"
        Switch-Private -Playing
        Assert-Unnamed 'a session at once' 10
      }
    }
    Step 'what the dialog of Windows opens in a private session: whether Windows lists it as recent (only written down)' {
      $recent = Join-Path $env:APPDATA 'Microsoft\Windows\Recent'
      $listed = { param([string]$Name)
        $links = @(Get-ChildItem $recent -Filter "$Name*" -File -ErrorAction Ignore).Count
        $wide = [Text.Encoding]::Unicode.GetBytes("$Name.mkv")
        $lists = @(Get-ChildItem (Join-Path $recent 'AutomaticDestinations'), (Join-Path $recent 'CustomDestinations') -File -ErrorAction Ignore | Where-Object {
            [Convert]::ToHexString([IO.File]::ReadAllBytes($_.FullName)).Contains([Convert]::ToHexString($wide)) } | ForEach-Object Name)
        "links in Recent: $links; jump lists: $($lists.Count) $($lists -join ', ')" }
      foreach ($case in @($true, 'Winter Garden'), @($false, 'Low Tide')) {
        Start-WithOneFilm
        if ($case[0]) { Switch-PrivateTo $true }
        $name = $case[1]
        Write-Line "  $name, before: $(& $listed $name)"
        Press (Find-Id 'HomeOpenButton' $MainWindow)
        # Another process of Windows shows it.
        $dialog = Wait-For 'the dialog of Windows' { $front = [Desk]::GetForegroundWindow(); if ([Desk]::ClassOf($front) -eq '#32770') { $front } } 20
        Start-Sleep -Seconds 1
        Set-Clipboard (Get-FilmPath $name) # the field for the name has the focus
        Send-Key 'Ctrl+V'; Start-Sleep -Milliseconds 500; Send-Key 'Enter'
        Find "$name*" 'Text' $MainWindow -Seconds 20 | Out-Null
        Start-Sleep -Seconds 5
        Write-Line "  $name, opened $($case[0] ? 'in a private session' : 'without a private session'): $(& $listed $name)"
      }
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# A film that waits under a song while the private session is switched.
Scenario 'media-panel-parked' {
  if (-not $StandIn) { Skip 'the media panel of Windows and a film that waits' $NoStandIn; return }
  Start-PanelReader
  $toHome = {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    $frame = [Desk]::FrameOf($MainWindow)
    [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + 300)); Start-Sleep -Milliseconds 300
    if (-not (Test-Shown 'Pick up where you left off*' 'Text' $MainWindow)) { Press (Find 'Home' 'Button' $MainWindow) }
    Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null
  }
  $playSong = { # from the Music window: only such a song lets the film wait, one from Explorer takes its place
    & $toHome
    $music = Open-Other 'Music'
    Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
    (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
    Press (Find 'Play First Light' 'Button' $music)
    Start-Sleep -Seconds 3
    Close-Window $music
    & $toHome
    Find-Id 'ParkedButton' $MainWindow | Out-Null
  }
  try {
    Step 'a film that only waited during the session has its name again when it comes back' {
      Start-WithOneFilm
      Open-InPlayer @(Get-FilmPath 'Blue Hour') 'Blue Hour'
      & $playSong
      Switch-PrivateTo $true
      Switch-PrivateTo $false
      Assert-Unnamed 'the song, which was open in the session'
      Press (Find-Id 'ParkedButton' $MainWindow)
      Find 'Blue Hour*' 'Text' $MainWindow | Out-Null
      Assert-Named 'Blue Hour' 'the film is back'
    }
    Step 'a film of the session that waits has no name when it comes back' {
      Start-WithOneFilm
      Switch-PrivateTo $true
      Open-InPlayer @(Get-FilmPath 'Blue Hour') 'Blue Hour'
      & $playSong
      Switch-PrivateTo $false
      Press (Find-Id 'ParkedButton' $MainWindow)
      Find 'Blue Hour*' 'Text' $MainWindow | Out-Null
      Assert-Unnamed 'the film of the session is back' 3
    }
    Step 'a film of the session that waits has its name again when it is chosen on Home' {
      Start-WithOneFilm # Home has this one by its History
      Switch-PrivateTo $true
      Open-InPlayer @(Get-FilmPath $Films[0]) $Films[0]
      & $playSong
      Switch-PrivateTo $false
      $card = Wait-For 'its card' { Find-All "*$($Films[0])*" 'Button' $MainWindow | Where-Object { $_.Current.Name -notlike 'More*' } | Select-Object -First 1 } 10
      Write-Line "  the card: '$($card.Current.Name)'"
      Save-Picture 'Home with a film that waits' $MainWindow
      Press $card
      Find "$($Films[0])*" 'Text' $MainWindow | Out-Null
      Assert-Named $Films[0] 'chosen on Home'
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# mpv tells the player its values once, at the start. Lost, the button and the panel of Windows say that a film which plays
# is paused, or that the sound is on when the viewer's mpv.conf has it off.
function Test-PlayButton { # whether it shows the two bars: the triangle leaves its upper right corner empty
  $box = (Find-Id 'PlayButton' $MainWindow).Current.BoundingRectangle
  $x = $box.X + $box.Width / 2; $y = $box.Y + $box.Height / 2
  (Get-Look ([System.Windows.Rect]::new($x + 2, $y - 8, 6, 3))).Contrast -gt 60
}
function Get-Mark([string]$Id) { # what is painted on a button, as light and dark
  $box = (Find-Id $Id $MainWindow).Current.BoundingRectangle
  $image = [System.Drawing.Bitmap]::new([int]$box.Width - 8, [int]$box.Height - 12)
  $graphics = [System.Drawing.Graphics]::FromImage($image)
  try {
    $graphics.CopyFromScreen([int]$box.X + 4, [int]$box.Y + 4, 0, 0, $image.Size)
    -join $(for ($y = 0; $y -lt $image.Height; $y++) { for ($x = 0; $x -lt $image.Width; $x++) { $image.GetPixel($x, $y).G -gt 110 ? '1' : '0' } })
  } finally { $graphics.Dispose(); $image.Dispose() }
}
function Get-Difference([string]$One, [string]$Other) { $n = 0; for ($i = 0; $i -lt $One.Length; $i++) { if ($One[$i] -ne $Other[$i]) { $n++ } }; $n }

Scenario 'playing-state' {
  if (-not $StandIn) { Skip 'whether a film that plays is said to play' $NoStandIn; return }
  Start-PanelReader
  $film = Get-FilmPath 'Blue Hour'
  try {
    Step 'after each of twenty starts with a film the button and the panel say that it plays' {
      New-Profile
      $panels = 0; $buttons = 0
      foreach ($turn in 1..20) {
        Start-Player @($film)
        $from = Get-PlayingTime
        Start-Sleep -Milliseconds 1500
        $said = (Read-Panel).Status
        $to = Get-PlayingTime
        $bars = Test-PlayButton
        Assert ($to -gt $from) "Start ${turn}: the film does not play."
        if ($said -ne 'Playing') { $panels++ }
        if (-not $bars) { $buttons++ }
        if ($turn -eq 1 -or ($panels + $buttons -gt 0 -and $panels + $buttons -le 2)) { Save-Picture "start $turn, the panel says $said" $MainWindow }
        Write-Line "  start ${turn}: from $from s to $to s, the panel says $said, the button that it $($bars ? 'plays' : 'is paused')"
        Stop-Player
      }
      Assert ($panels + $buttons -eq 0) "Of 20 films that played the panel called $panels paused, and the button $buttons."
    }
    Step 'after each of ten starts the button shows that mpv.conf has the sound off' {
      Start-Player @($film)
      Get-PlayingTime | Out-Null
      $on = Get-Mark 'SpeakerBtn'
      Send-Key 'M'; Start-Sleep -Seconds 1; Get-PlayingTime | Out-Null
      $off = Get-Mark 'SpeakerBtn'
      Save-Picture 'the sound is off' $MainWindow
      Stop-Player
      Write-Line "  on and off differ in $(Get-Difference $on $off) points"
      Assert ((Get-Difference $on $off) -gt 10) 'The button is the same with the sound on and off.'
      'mute=yes' | Set-Content (Join-Path $Profiles 'mpv.conf')
      $wrong = 0
      foreach ($turn in 1..10) {
        Start-Player @($film)
        Get-PlayingTime | Out-Null
        $mark = Get-Mark 'SpeakerBtn'
        $shown = (Get-Difference $mark $off) -lt (Get-Difference $mark $on) ? 'off' : 'on'
        if ($shown -ne 'off') { $wrong++; if ($wrong -eq 1) { Save-Picture 'the sound is off and shown as on' $MainWindow } }
        Write-Line "  start ${turn}: the sound is shown as $shown"
        Stop-Player
      }
      Assert ($wrong -eq 0) "At $wrong of 10 starts the sound was shown as on."
    }
  } finally { Remove-Item (Join-Path $Profiles 'mpv.conf') -ErrorAction Ignore; if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# A choice of the viewer after a private session counts as opening it anew (#1627).
Scenario 'chosen-youtube' {
  if (-not $StandIn) { Skip 'a YouTube video chosen after a private session' $NoStandIn; return }
  Start-PanelReader
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $heading = 'You stopped in a YouTube video'
  $begin = {
    param([string[]]$Open)
    New-Profile
    Save-YouTubeSignIn
    Set-YouTubeAnswers $server
    $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
    Save-YtDlp $server.Port 300
    Start-Player
    Set-Size $MainWindow 1280 800
    Switch-PrivateTo $true
    Open-InPlayer $Open 'The page of uicheck0002'
    Step-Forward 1
    Switch-PrivateTo $false -Playing
    Assert-Unnamed 'the session is over'
  }
  $choose = { # the same video, in the YouTube window
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    $frame = [Desk]::FrameOf($MainWindow)
    [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + 300)); Start-Sleep -Milliseconds 300
    Press (Find 'Home' 'Button' $MainWindow)
    $window = Open-Other 'YouTube'
    Open-Feed 'Subscriptions' $window
    Press (Find-Video 'How a tide clock' $window)
    Start-Sleep -Seconds 3
    Close-Window $window
    Assert-Named 'The page of uicheck0002' 'chosen in the YouTube window'
  }
  try {
    Step 'a video of the session that is chosen after it waits at its place after the next start' {
      & $begin @('https://www.youtube.com/watch?v=uicheck0002')
      & $choose
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      $time = Get-PlayingTime
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Find $heading 'Text' $MainWindow | Out-Null
      $place = Get-Seconds (Find-Id 'WaitingTime' $MainWindow).Current.Name
      Save-Picture 'the video waits' $MainWindow
      Write-Line "  closed at $time s, it waits at $place s"
      Assert ($time -gt 30 -and $place -ge $time - 2 -and $place -le $time + 15) "It was closed at $time s and waits at $place s."
    }
    Step 'of a playlist of the session the chosen video has a name, the next one has not, and the queue does not come back' {
      $list = Join-Path $Media 'chosen.m3u'
      '#EXTM3U', 'https://www.youtube.com/watch?v=uicheck0002', 'https://www.youtube.com/watch?v=uicheck0003' | Set-Content $list
      & $begin @($list)
      & $choose
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find 'The page of uicheck0003' 'Text' $MainWindow -Seconds 20 | Out-Null
      Assert-Unnamed 'after Next' 3
      Stop-Player
      Start-Player
      Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null
      Start-Sleep -Seconds 2
      Save-Picture 'nothing waits' $MainWindow
      Assert (-not (Test-Shown $heading 'Text' $MainWindow)) 'The queue came back.'
      Assert (-not (Read-History).ContainsKey('https://www.youtube.com/watch?v=uicheck0003')) 'The next video is in History.'
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# A video that waits from the last start, and a private session (#1627).
Scenario 'waiting-private' {
  if (-not $StandIn) { Skip 'a video that waits and is played in a private session' $NoStandIn; return }
  Start-PanelReader
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    Step 'the video that waits, played in a session that ends at once, has no name and no new place' {
      Start-InWaitingVideo $server
      $address = 'https://www.youtube.com/watch?v=uicheck0001'
      $was = Get-Place $address
      Switch-PrivateTo $true
      Press (Find-All 'Play' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
      Wait-Gone 'You stopped in a YouTube video' 'Text' 10
      Switch-Private -Playing
      # The video loads at this moment, and where it goes on may be said over the end of the session.
      Wait-For 'the end of the session' { (Test-Shown 'Private session off' 'Text' $MainWindow) -or (Test-Shown 'Resumed at*' 'Text' $MainWindow) } 3 | Out-Null
      Start-Sleep -Seconds 2
      Assert-Unnamed 'the session is over' 3
      Step-Forward 2
      $time = Get-PlayingTime
      Close-Media
      Write-Line "  the place $was, played on to $time s, after it $(Get-Place $address)"
      Assert ($time -gt $was + 30) 'It was not played on.'
      Assert ((Get-Place $address) -eq $was) "Its place was $was and is $(Get-Place $address)."
    }
    Step 'a private queue that comes to the video that waited gives it no name, until it is chosen on Home' {
      New-Profile
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
      Save-YtDlp $server.Port 300
      $list = Join-Path $Media 'two-videos.m3u'
      '#EXTM3U', 'https://www.youtube.com/watch?v=uicheck0002', 'https://www.youtube.com/watch?v=uicheck0003' | Set-Content $list
      Start-Player
      Set-Size $MainWindow 1280 800
      Open-InPlayer @($list) 'The page of uicheck0002'
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find 'The page of uicheck0003' 'Text' $MainWindow -Seconds 20 | Out-Null
      Start-Sleep -Seconds 3
      Step-Forward 1
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
      Switch-PrivateTo $true
      Press (Find-Id 'WaitingUpNextButton' $MainWindow)
      Start-Sleep -Milliseconds 700
      Save-Picture 'Up Next of the video that waits' $MainWindow
      $rows = Find-Id 'UpNextList' $MainWindow
      $texts = [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::Text)
      $first = $rows.FindAll($Descendants, $texts) | Where-Object { $_.Current.Name -match '[a-z]' -and $_.Current.Name -cne 'NEXT' -and $_.Current.Name -ne 'Drag to reorder' } |
        Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -First 1
      Assert $first 'Up Next has no rows.'
      Write-Line "  the first row: '$($first.Current.Name)'"
      Click $first
      Find 'The page of uicheck0002' 'Text' $MainWindow -Seconds 20 | Out-Null
      Start-Sleep -Seconds 3
      Assert-Unnamed 'the first one, in the session'
      if (Test-UpNext) { Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700 }
      Switch-PrivateTo $false -Playing
      Assert (Read-Panel 'seek 592').Taken 'The place was not taken.'
      Find 'The page of uicheck0003' 'Text' $MainWindow -Seconds 40 | Out-Null # the first has ended
      Start-Sleep -Seconds 2
      Assert-Unnamed 'the one that waited, after the session' 3
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      $frame = [Desk]::FrameOf($MainWindow)
      [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + 300)); Start-Sleep -Milliseconds 300
      Press (Find 'Home' 'Button' $MainWindow)
      $card = Wait-For 'its card' { Find-All '*uicheck0003*' 'Button' $MainWindow | Where-Object { $_.Current.Name -notlike 'More*' } | Select-Object -First 1 } 10
      Write-Line "  the card: '$($card.Current.Name)'"
      Press $card
      Assert-Named 'The page of uicheck0003' 'chosen on Home'
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'chosen-jellyfin' {
  if (-not $StandIn) { Skip 'a Jellyfin film chosen after a private session' $NoStandIn; return }
  Start-PanelReader
  $server = New-JellyfinServer -Playable
  try {
    foreach ($paused in $false, $true) {
      Step "the card of a Jellyfin film of the session gives its name back, $($paused ? 'and it stays paused' : 'and it plays on at its place')" {
        New-Profile
        Start-Player
        Set-Size $MainWindow 1280 800
        $window = Open-JellyfinSignedIn $server
        Find 'Harbour Bell*' 'ListItem' $window -Seconds 15 | Out-Null
        Switch-PrivateTo $true
        [Desk]::SetForegroundWindow($window) | Out-Null
        $row = Find 'Harbour Bell*' 'ListItem' $window
        $row.SetFocus(); Send-Key 'Enter'
        Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
        Start-Sleep -Seconds 3
        Close-Window $window
        Assert-Unnamed 'in the session'
        Step-Forward 2
        Switch-PrivateTo $false -Playing
        Assert-Unnamed 'the session is over'
        if ($paused) { Assert (Read-Panel 'pause').Taken 'Pause was not taken.'; Start-Sleep -Seconds 1 }
        $time = Get-PlayingTime
        Press (Find 'Home' 'Button' $MainWindow)
        $card = Find 'Harbour Bell*' 'Button' $MainWindow -Seconds 15
        Write-Line "  the card: '$($card.Current.Name)'"
        Save-Picture 'Home with the card' $MainWindow
        Press $card
        Assert-Named 'Harbour Bell' 'its card was chosen'
        Start-Sleep -Seconds 2
        $now = Get-PlayingTime; Start-Sleep -Seconds 2; $later = Get-PlayingTime
        Save-Picture 'the film after its card' $MainWindow
        Write-Line "  it was at $time s, is at $now s, and two seconds later at $later s"
        Assert ($time -gt 30 -and $now -ge $time - 2 -and $now -le $time + 25) "It was at $time s and is at $now s."
        Assert (($later -gt $now) -eq (-not $paused)) ($paused ? 'It plays.' : 'It is paused.')
      }
    }
    Write-Calls $server
  } finally { $server.Dispose(); if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# A saved playlist of the three songs, as the account that signs in here would keep it.
function Save-SongPlaylist($Server) {
  $hash = { param([string]$Text) [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($Text))).ToLowerInvariant() }
  $account = & $hash "http://127.0.0.1:$($Server.Port)`0$([guid](Get-Item32 8))`0$([guid](Get-Item32 9))"
  $entries = foreach ($n in 301..303) {
    @{ label = "Song $($n - 300)"; source = @{ kind = 'jellyfin'; profile = (& $hash "$account`0"); item = "$([guid](Get-Item32 $n))"; edition = (Get-Item32 $n) } }
  }
  @{ version = 1; playlists = @(@{ id = [guid]::NewGuid().ToString(); label = 'Evening songs'; content = @{ kind = 'snapshot'; entries = @($entries) } }) } |
    ConvertTo-Json -Depth 8 | Set-Content (Join-Path $Profiles 'playlists.json')
}

# A library that the server lists and does not open. What was open through the others stays.
$Refused = 'This Jellyfin account cannot access that resource.'
function Open-Row([string]$Name, [IntPtr]$Window) {
  [Desk]::SetForegroundWindow($Window) | Out-Null
  (Find "$Name*" 'ListItem' $Window -Seconds 15).SetFocus()
  Send-Key 'Enter'
}
function Write-Page([string]$When, [IntPtr]$Window) {
  $said = @(Find-All '' 'Text' $Window | ForEach-Object { $_.Current.Name } | Where-Object { $_ -match 'cannot|not available|not in your|again|nothing' })
  $rows = @(Find-All '' 'ListItem' $Window | ForEach-Object { $_.Current.Name })
  Write-Line "  ${When}: the page '$((Find-Id 'PageTitle' $Window).Current.Name)', $($rows.Count) rows: $(($rows | Select-Object -First 5) -join ' / '); it says '$($said -join ' / ')'"
}
function Open-Refused([IntPtr]$Window) {
  Open-Row 'Closed shelf' $Window
  Find $Refused 'Text' $Window | Out-Null
  Start-Sleep -Seconds 1
  Write-Page 'refused' $Window
}
function Open-FilmsAfter([IntPtr]$Window) {
  if (Find-All 'Back' 'Button' $Window) { Press (Find 'Back' 'Button' $Window); Start-Sleep -Milliseconds 500 }
  Open-Row 'Films' $Window
  Start-Sleep -Seconds 2
  Write-Page 'the other library' $Window
  Save-Picture 'the other library' $Window
  Assert ((Find-Id 'PageTitle' $Window).Current.Name -eq 'Films') 'The other library is not the page.'
  Find 'Cold Front*' 'ListItem' $Window -Seconds 3 | Out-Null
}

Scenario 'jellyfin-refused' {
  $server = New-JellyfinServer -Refusing
  try {
    foreach ($look in $Looks[0], $Looks[2]) {
      $where = Get-LookName $look
      Set-TextSize $look.Size
      New-Profile -Theme $look.Theme
      Start-Player
      $script:JellyfinBrowser = [IntPtr]::Zero
      Step "${where}: a film marked for adults is in no list" {
        $script:JellyfinBrowser = Open-JellyfinSignedIn $server
        Set-Size $JellyfinBrowser ($look.Width -eq 760 ? 760 : 980) 700
        Find 'Northern Harbour*' 'ListItem' $JellyfinBrowser -Seconds 15 | Out-Null
        Assert (-not (Test-Shown 'Midnight Cabaret*' '' $JellyfinBrowser)) 'It is on the first page.'
        Open-Row 'Films' $JellyfinBrowser
        Find 'Northern Harbour*' 'ListItem' $JellyfinBrowser | Out-Null # the row that comes after it
        Assert (-not (Test-Shown 'Midnight Cabaret*' '' $JellyfinBrowser)) 'It is in its library.'
        Assert (-not (Test-Shown 'Midnight Cabaret*' '' $MainWindow)) 'It is on Home.'
        Press (Find 'Back' 'Button' $JellyfinBrowser); Start-Sleep -Milliseconds 500
      }
      Step "${where}: a library that is refused while nothing plays says so" {
        try { Open-Refused $JellyfinBrowser } finally { Save-Picture "$where, refused" $JellyfinBrowser }
      }
      Step "${where}: the other library opens after it" { Open-FilmsAfter $JellyfinBrowser }
      Stop-Player
    }
    Write-Calls $server
  } finally { Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; $server.Dispose() }
}

# The server is away when the private session is switched: the account and the film stay (#1673).
Scenario 'jellyfin-away' {
  if (-not $StandIn) { Skip 'a server that is away when the private session is switched' $NoStandIn; return }
  $server = New-JellyfinServer -Playable
  $script:Away = $false
  try {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    $script:JellyfinBrowser = [IntPtr]::Zero
    $playsOn = {
      $time = Get-PlayingTime; Start-Sleep -Seconds 3; $later = Get-PlayingTime
      Write-Line "  the film was at $time s and is at $later s"
      Assert ($later -gt $time) 'The film does not play.'
    }
    Step 'the private session begins while the server is away: the film plays on' {
      $script:JellyfinBrowser = Open-JellyfinSignedIn $server # not to be remembered
      Open-Row 'Harbour Bell' $JellyfinBrowser
      Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
      Start-Sleep -Seconds 3
      $server.Refuse('^GET /UserViews', 503); $script:Away = $true
      Switch-PrivateTo $true -Playing
      Start-Sleep -Seconds 3
      Save-Picture 'the film while the server is away' $MainWindow
      & $playsOn
    }
    Step 'the window says so, lists nothing, and the viewer is still signed in' {
      Write-Page 'the server is away' $JellyfinBrowser
      [Desk]::SetForegroundWindow($JellyfinBrowser) | Out-Null; Start-Sleep -Milliseconds 700
      Save-Picture 'the server is away' $JellyfinBrowser
      Assert (-not (Test-Shown 'Password*' '' $JellyfinBrowser)) 'It asks for a sign-in.'
      Find 'Try again' 'Button' $JellyfinBrowser | Out-Null
      Find '*You are still signed in.' 'Text' $JellyfinBrowser | Out-Null
      Assert (-not (Find-All 'Films' 'ListItem' $JellyfinBrowser)) 'It still lists a library.'
    }
    Step 'Try again lists all once the server is back, and the film plays on' {
      Assert $script:Away 'The server was not away.'
      $server.Allow()
      Press (Find 'Try again' 'Button' $JellyfinBrowser)
      Find 'Films' 'ListItem' $JellyfinBrowser -Seconds 15 | Out-Null
      Start-Sleep -Seconds 1
      [Desk]::SetForegroundWindow($JellyfinBrowser) | Out-Null; Start-Sleep -Milliseconds 700
      Save-Picture 'the server is back' $JellyfinBrowser
      Assert (-not (Test-Shown '*You are still signed in.' 'Text' $JellyfinBrowser)) 'It still says that the server is away.'
      Assert (-not (Find-All 'Try again' 'Button' $JellyfinBrowser)) 'It still offers to try again.'
      & $playsOn
    }
    Write-Calls $server
  } finally { $server.Dispose() }
}
Scenario 'jellyfin-refused-film' {
  if (-not $StandIn) { Skip 'a library that is refused while a film plays' $NoStandIn; return }
  $server = New-JellyfinServer -Playable -Refusing
  try {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    $script:JellyfinBrowser = [IntPtr]::Zero
    Step 'a library is refused while a film of another one plays' {
      $script:JellyfinBrowser = Open-JellyfinSignedIn $server
      Open-Row 'Harbour Bell' $JellyfinBrowser
      Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
      Start-Sleep -Seconds 3
      try { Open-Refused $JellyfinBrowser } finally { Save-Picture 'refused while a film plays' $JellyfinBrowser }
    }
    Step 'the library of the film still opens' { Open-FilmsAfter $JellyfinBrowser }
    Step 'the film plays on' {
      $time = Get-PlayingTime; Step-Forward 1; $later = Get-PlayingTime
      Save-Picture 'the film after the refusal' $MainWindow
      Write-Line "  it was at $time s and is at $later s"
      Assert ($later -gt $time) 'It does not play.'
    }
    Step 'the libraries open when the film is closed' {
      Close-Media
      Start-Sleep -Seconds 2
      Write-Page 'the film is closed' $JellyfinBrowser
      Save-Picture 'the film is closed' $JellyfinBrowser
      Open-FilmsAfter $JellyfinBrowser
    }
    Write-Calls $server
  } finally { $server.Dispose() }
}

function Skip-Song { # between two songs the player has no panel for a moment
  $said = Wait-For 'the panel' { $read = Read-Panel 'next'; if ($read.Error -notlike 'no session*') { $read } } 5
  Assert $said.Taken "Next was not taken. $($said.Error)"
}

Scenario 'jellyfin-refused-song' {
  if (-not $StandIn) { Skip 'a library that is refused while a song plays' $NoStandIn; return }
  Start-PanelReader
  $server = New-JellyfinServer -Refusing
  try {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    $script:JellyfinBrowser = [IntPtr]::Zero; $script:Chosen = $false
    Step 'the songs of an album play one after another' {
      $script:JellyfinBrowser = Open-JellyfinSignedIn $server
      Open-Row 'Records' $JellyfinBrowser
      Open-Row 'Evening Tide' $JellyfinBrowser
      Open-Row 'First Light' $JellyfinBrowser
      Assert-Named 'First Light' 'chosen'
      Skip-Song
      Assert-Named 'Slow Water' 'the next one'
      Skip-Song
      Assert-Named 'A Very Long Name' 'the last one'
      Open-Row 'First Light' $JellyfinBrowser
      Assert-Named 'First Light' 'chosen again'
      $script:Chosen = $true
    }
    Step 'the song plays on when another library is refused' {
      foreach ($press in 1..2) { Press (Find 'Back' 'Button' $JellyfinBrowser); Start-Sleep -Milliseconds 500 }
      try { Open-Refused $JellyfinBrowser } finally { Save-Picture 'refused while a song plays' $JellyfinBrowser }
      Save-Picture 'the player after the refusal' $MainWindow
      $read = Read-Panel
      Write-Line "  the panel: $(Get-PanelText $read)"
      Assert ($read.Title -like 'First Light*' -and $read.Status -eq 'Playing') 'The song does not play.'
    }
    Step 'the song plays on after what was loaded before the refusal' { # the first piece of it is some 16 s long
      Assert $Chosen 'The first step has not come so far.'
      $time = Get-PlayingTime; Start-Sleep -Seconds 24; $later = Get-PlayingTime; $read = Read-Panel
      Save-Picture 'the song half a minute after the refusal' $MainWindow
      Write-Line "  it was at $time s and is at $later s; the panel: $(Get-PanelText $read)"
      Assert ($later -ge $time + 20 -and $read.Status -eq 'Playing') "It has stopped at $later s."
    }
    Step 'the next song of the album comes after the refusal' {
      Assert $Chosen 'The first step has not come so far.'
      try {
        Skip-Song
        Assert-Named 'Slow Water' 'the next one'
      } finally { Save-Picture 'the next song after the refusal' $MainWindow }
    }
    Write-Calls $server
  } finally { $server.Dispose(); if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'jellyfin-refused-song-end' {
  if (-not $StandIn) { Skip 'the end of a song after a refusal' $NoStandIn; return }
  Start-PanelReader
  $server = New-JellyfinServer -Refusing
  try {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    $script:JellyfinBrowser = [IntPtr]::Zero; $script:Chosen = $false
    Step 'at the end of a song the next one begins' {
      $script:JellyfinBrowser = Open-JellyfinSignedIn $server
      Open-Row 'Records' $JellyfinBrowser
      Open-Row 'Evening Tide' $JellyfinBrowser
      Open-Row 'First Light' $JellyfinBrowser
      Assert-Named 'First Light' 'chosen'
      Assert (Read-Panel 'seek 108').Taken 'The place was not taken.'
      Assert-Named 'Slow Water' 'after its end'
      Open-Row 'First Light' $JellyfinBrowser
      Assert-Named 'First Light' 'chosen again'
      $script:Chosen = $true
    }
    Step 'it begins after the refusal of another library too' {
      Assert $Chosen 'The step before has not come so far.'
      foreach ($press in 1..2) { Press (Find 'Back' 'Button' $JellyfinBrowser); Start-Sleep -Milliseconds 500 }
      Assert (Read-Panel 'seek 108').Taken 'The place was not taken.'
      Start-Sleep -Seconds 1
      Open-Refused $JellyfinBrowser
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      try { Assert-Named 'Slow Water' 'after its end' } finally {
        Write-Line "  the song stands at $(Get-PlayingTime) s"
        Save-Picture 'the end of the song after the refusal' $MainWindow
      }
    }
    Write-Calls $server
  } finally { $server.Dispose(); if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'jellyfin-refused-playlist' {
  if (-not $StandIn) { Skip 'a saved playlist after a refusal' $NoStandIn; return }
  Start-PanelReader
  $server = New-JellyfinServer -Refusing
  try {
    New-Profile
    Save-SongPlaylist $server
    Start-Player
    Set-Size $MainWindow 1280 800
    $script:JellyfinBrowser = $script:Lists = [IntPtr]::Zero; $script:Chosen = $false
    $play = {
      [Desk]::SetForegroundWindow($Lists) | Out-Null
      Press (Find 'Play this playlist' 'Button' $Lists)
      Assert-Named 'Song 1' 'the playlist is played'
    }
    Step 'the songs of a saved playlist play one after another' {
      $script:JellyfinBrowser = Open-JellyfinSignedIn $server
      $script:Lists = Open-Playlists
      Select-Playlist 'Evening songs' $Lists
      Save-Picture 'the saved playlist' $Lists
      & $play
      Skip-Song
      Assert-Named 'Song 2' 'the next one'
      Skip-Song
      Assert-Named 'Song 3' 'the last one'
      & $play
      $script:Chosen = $true
    }
    # The window says what plays. The panel of Windows is told by the player, and is asked by a program that may lose it.
    $next = {
      Skip-Song
      Wait-For 'Song 2 in the window' { (Find-Id 'TitleText' $MainWindow).Current.Name -eq 'Song 2' } 15 | Out-Null
      try { Assert-Named 'Song 2' 'the next one' }
      catch {
        $old = Get-PanelText (Read-Panel); $Panel.Kill(); Start-PanelReader
        Write-Line "  the window says 'Song 2'; the reader of the panel says $old; a new reader says $(Get-PanelText (Read-Panel))"
        throw
      }
    }
    Step 'the next song comes some seconds after Play' {
      Assert $Chosen 'The step before has not come so far.'
      Start-Sleep -Seconds 2
      & $next
      & $play
    }
    Step 'the next song comes after the refusal of a library' {
      Assert $Chosen 'The step before has not come so far.'
      Open-Refused $JellyfinBrowser
      $then = Read-Panel
      Write-Line "  the panel: $(Get-PanelText $then)"
      Assert ($then.Title -like 'Song 1*' -and $then.Status -eq 'Playing') 'The song does not play.'
      try { & $next } finally { Save-Picture 'the saved playlist after the refusal' $MainWindow }
    }
    Write-Calls $server
  } finally { $server.Dispose(); if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# The library that the album comes from is refused (#1646).
Scenario 'jellyfin-refused-own' {
  if (-not $StandIn) { Skip 'the library of the album is refused' $NoStandIn; return }
  Start-PanelReader
  try {
    foreach ($more in $false, $true) {
      $server = New-JellyfinServer -Refusing
      try {
        Step "the library of the album that plays is refused$($more ? ', and a song of this computer is next' : '')" {
          New-Profile
          Start-Player
          Set-Size $MainWindow 1280 800
          $window = Open-JellyfinSignedIn $server
          Open-Row 'Records' $window
          Open-Row 'Evening Tide' $window
          Open-Row 'First Light' $window
          Assert-Named 'First Light' 'chosen'
          if ($more) {
            [Desk]::SetForegroundWindow($MainWindow) | Out-Null
            $frame = [Desk]::FrameOf($MainWindow)
            [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + 300)); Start-Sleep -Milliseconds 300
            Press (Find 'Home' 'Button' $MainWindow)
            $music = Open-Other 'Music'
            (Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
            Find 'Play Evening Tide' 'Button' $music | Out-Null
            (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -Last 1).SetFocus(); Send-Key 'Menu'
            Press (Find 'Play Next' 'MenuItem')
            Start-Sleep -Seconds 1
            Save-Picture 'a song of this computer is next' $music
            Close-Window $music
          }
          [Desk]::SetForegroundWindow($window) | Out-Null
          foreach ($press in 1..2) { Press (Find 'Back' 'Button' $window); Start-Sleep -Milliseconds 500 }
          $server.Refuse("^GET /Items\?.*parentId=$(Get-Item32 2)\b", 401)
          Open-Row 'Records' $window
          $watch = [Diagnostics.Stopwatch]::StartNew()
          try { Find 'Your Jellyfin account cannot open this album any more' 'Text' $MainWindow -Seconds 6 | Out-Null }
          finally { Save-Picture "refused, the player$($more ? ' with a song next' : '')" -Screen }
          Write-Line "  the message came after $($watch.ElapsedMilliseconds) ms"
          Write-Page 'refused' $window
          if ($more) {
            Assert-Named 'Evening Tide' 'after the refusal'
            Assert ($Read.Status -eq 'Playing') 'The song does not play.'
            [Desk]::SetForegroundWindow($MainWindow) | Out-Null
            Click (Find 'Open Now Playing' 'Text' $MainWindow); Start-Sleep -Seconds 1
            $rows = (Open-UpNext) ? (Get-UpNext) : @() # one song alone has no list
            Write-Line "  Up Next: '$($rows -join ' / ')'"
            Find 'NOW PLAYING' 'Text' $MainWindow | Out-Null
            foreach ($song in 'First Light', 'Slow Water', 'A Very Long Name*') { Assert (-not (Test-Shown $song 'Text' $MainWindow)) "'$song' is still in the window." }
          } else {
            Start-Sleep -Seconds 1
            $read = Read-Panel
            Write-Line "  the panel: $(Get-PanelText $read)"
            Assert ($read.Error -like 'no session*' -or $read.Status -ne 'Playing') 'Something plays.'
            $rows = (Open-UpNext) ? (Get-UpNext) : @()
            Write-Line "  Up Next: '$($rows -join ' / ')'"
            foreach ($song in 'First Light', 'Slow Water', 'A Very Long Name*') { Assert (-not (Test-Shown $song 'Text' $MainWindow)) "'$song' is still in the window." }
          }
          Save-Picture "after the refusal$($more ? ', a song' : '')" $MainWindow
        }
        Stop-Player
      } finally { $server.Dispose() }
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

function Start-Album($Server) { # and its window, with the album open
  New-Profile
  Start-Player
  Set-Size $MainWindow 1280 800
  $script:JellyfinBrowser = Open-JellyfinSignedIn $Server
  Open-Row 'Records' $JellyfinBrowser
  Open-Row 'Evening Tide' $JellyfinBrowser
  Open-Row 'First Light' $JellyfinBrowser
  Assert-Named 'First Light' 'chosen'
}
function Add-OwnSong([string]$Title = 'Evening Tide') { # a song of this computer, at the end of the queue of songs
  $music = Open-Other 'Music'
  (Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
  Find "Play $Title" 'Button' $music | Out-Null
  (Find-All "$Title*" 'ListItem' $music | Select-Object -Last 1).SetFocus(); Send-Key 'Menu'
  Press (Find 'Add to Queue' 'MenuItem')
  Start-Sleep -Seconds 1
  $script:MusicSaid = @(Find-All '' 'Text' $music | ForEach-Object { $_.Current.Name } | Where-Object { $_ -match 'queue|Play something|added|plays' }) -join ' / '
  Close-Window $music
}
function Open-HomePage {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  $frame = [Desk]::FrameOf($MainWindow)
  foreach ($y in 280, 300) { [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int]($frame.Top + $y)) }
  Start-Sleep -Milliseconds 300
  if (-not (Test-Shown 'Pick up where you left off*' 'Text' $MainWindow)) { Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700 }
}
function Refuse-Album($Server) {
  [Desk]::SetForegroundWindow($JellyfinBrowser) | Out-Null
  foreach ($press in 1..2) { Press (Find 'Back' 'Button' $JellyfinBrowser); Start-Sleep -Milliseconds 500 }
  $Server.Refuse("^GET /Items\?.*parentId=$(Get-Item32 2)\b", 401)
  Open-Row 'Records' $JellyfinBrowser
  Find $Refused 'Text' $JellyfinBrowser | Out-Null
  Start-Sleep -Seconds 1
}

# What the viewer has put beside an album stays when its library is refused (#1646).
Scenario 'jellyfin-refused-own-kept' {
  if (-not $StandIn) { Skip 'a file beside an album that is refused' $NoStandIn; return }
  Start-PanelReader
  try {
    Step 'without auto-advance the song ends, and the file of the viewer stays in Up Next' {
      $server = New-JellyfinServer -Refusing
      try {
        Start-Album $server
        Open-HomePage
        Add-OwnSong
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Click (Find 'Open Now Playing' 'Text' $MainWindow); Start-Sleep -Seconds 1
        Assert (Open-UpNext) 'Up Next has not opened.'
        Press (Find-Id 'AutoAdvanceButton' $MainWindow); Start-Sleep -Milliseconds 700
        $before = Get-UpNext
        Write-Line "  before: $($before -join ' / ')"
        Save-Picture 'Up Next before the refusal' $MainWindow
        Assert ($before -match 'Evening Tide$') 'The file was not added.' # by the name of its file, until it is loaded
        Refuse-Album $server
        $panel = Get-PanelText (Read-Panel)
        Save-Picture 'after the refusal, without auto-advance' $MainWindow
        Write-Line "  after: the panel $panel"
        Assert ($panel -notlike '*Playing*') 'Something plays.'
        $rows = (Open-UpNext) ? (Get-UpNext) : @()
        Save-Picture 'Up Next after the refusal, without auto-advance' $MainWindow
        Write-Line "  Up Next: '$($rows -join ' / ')'"
        Assert (($rows -match 'Evening Tide$') -or (Test-Shown '*Evening Tide' 'Text' $MainWindow)) 'The file of the viewer is gone from the queue.'
        foreach ($song in 'First Light', 'Slow Water', 'A Very Long Name*') { Assert (-not (Test-Shown $song 'Text' $MainWindow)) "'$song' is still in the window." }
      } finally { Stop-Player; $server.Dispose() }
    }
    Step 'an album that waits under a film leaves the file of the viewer behind the way back' {
      $server = New-JellyfinServer -Refusing
      try {
        Start-Album $server
        Open-HomePage
        Add-OwnSong
        Open-InPlayer @((Get-FilmPath $Films[1])) $Films[1]
        Open-HomePage
        $back = Find-Id 'ParkedButton' $MainWindow
        Write-Line "  before: '$($back.Current.Name)'"
        Save-Picture 'the album waits' $MainWindow
        Refuse-Album $server
        Open-HomePage
        Save-Picture 'the album was refused while it waited' $MainWindow
        $back = Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ParkedButton' -and -not $_.Current.BoundingRectangle.IsEmpty } | Select-Object -First 1
        Assert $back 'There is no way back to the music.'
        Write-Line "  after: '$($back.Current.Name)'"
        Press $back
        Assert-Named 'Evening Tide' 'the way back'
        Save-Picture 'back at the file of the viewer' $MainWindow
      } finally { Stop-Player; $server.Dispose() }
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# An album with songs of this computer behind it stops when its library is refused, since auto-advance is off.
$Stopped = 'The queue has stopped'
$OwnSong = Join-Path $Media 'Music\Evening Tide\03 Evening Tide.mp3'
function Stop-AlbumQueue($Server, [string[]]$Own = @('Evening Tide'), [switch]$Private, [switch]$OnHome) { # -OnHome: with a card of "Slow Water"
  New-Profile
  if ($OnHome) {
    $file = Join-Path $Profiles 'history.json'
    $history = Get-Content $file -Raw | ConvertFrom-Json -AsHashtable
    $history[(Join-Path $Media 'Music\Evening Tide\02 Slow Water.mp3')] = [ordered]@{ Position = 40; Duration = 120; Finished = $false; LastOpenedUtc = [DateTime]::UtcNow.ToString('o'); Title = 'Slow Water'
      Bookmarks = @(); UserChapters = @() }
    $history | ConvertTo-Json -Depth 6 | Set-Content $file
  }
  Start-Player
  Set-Size $MainWindow 1280 800
  $script:JellyfinBrowser = Open-JellyfinSignedIn $Server
  if ($Private) { Switch-PrivateTo $true; Start-Sleep -Seconds 1 }
  Open-Row 'Records' $JellyfinBrowser
  Open-Row 'Evening Tide' $JellyfinBrowser
  Open-Row 'First Light' $JellyfinBrowser
  Wait-For 'the song' { (Find-Id 'TitleText' $MainWindow).Current.Name -eq 'First Light' } 15 | Out-Null
  Start-Sleep -Seconds 1
  Open-HomePage
  foreach ($title in $Own) { Add-OwnSong $title }
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Click (Find 'Open Now Playing' 'Text' $MainWindow); Start-Sleep -Seconds 1
  Assert (Open-UpNext) 'Up Next has not opened.'
  Press (Find-Id 'AutoAdvanceButton' $MainWindow); Start-Sleep -Milliseconds 700
  Write-Line "  before: $((Get-UpNext) -join ' / ')"
  Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700
  Refuse-Album $Server
  Close-Window $JellyfinBrowser
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Find $Stopped 'Text' $MainWindow | Out-Null
  Write-Line "  '$Stopped', '$((Find-Id 'WaitingReason' $MainWindow).Current.Name)'"
}
function Start-Stopped { # Play on the bar
  Press (Find-All 'Play' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
}

Scenario 'stopped-queue' {
  if (-not $StandIn) { Skip 'a queue that has stopped' $NoStandIn; return }
  Start-PanelReader
  $in = { param([scriptblock]$Do) $server = New-JellyfinServer -Refusing; try { & $Do } finally { Stop-Player; $server.Dispose() } }
  try {
    Step 'Play on the bar plays the file of the viewer' {
      & $in {
        Stop-AlbumQueue $server
        Save-Picture 'the queue has stopped' $MainWindow
        Start-Stopped
        Assert-Named 'Evening Tide' 'Play on the bar'
        Assert ($script:Read.Status -eq 'Playing') 'It does not play.'
        Start-Sleep -Seconds 2
        Stop-Player
        Write-Line "  History has the song: $((Read-History).ContainsKey($OwnSong))" # for the step with a private session
      }
    }
    foreach ($entry in 'Slow Water', 'Evening Tide') { # the first one is where the queue stands
    Step "the $($entry -eq 'Evening Tide' ? 'first' : 'second') entry in Up Next plays when it is pressed" {
      & $in {
        Stop-AlbumQueue $server @('Evening Tide', 'Slow Water')
        Press (Find-Id 'WaitingUpNextButton' $MainWindow); Start-Sleep -Milliseconds 700
        Write-Line "  Up Next: $((Get-UpNext) -join ' / ')"
        Save-Picture 'Up Next of the queue that has stopped' $MainWindow
        $texts = [System.Windows.Automation.PropertyCondition]::new($ByType, [System.Windows.Automation.ControlType]::Text)
        $first = (Find-Id 'UpNextList' $MainWindow).FindAll($Descendants, $texts) | Where-Object { $_.Current.Name -match "$entry`$" } | Select-Object -First 1
        Assert $first 'The entry is not there.'
        Click $first
        try { Assert-Named $entry 'the entry was pressed' } finally { Save-Picture "$entry was pressed" $MainWindow }
        Assert ($script:Read.Status -eq 'Playing') 'It does not play.'
      }
    }
    }
    Step 'a song that is added to it plays after the one where it stands' {
      & $in {
        Stop-AlbumQueue $server
        Add-OwnSong 'Slow Water'
        Write-Line "  the Music window says '$MusicSaid'"
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Start-Stopped
        Assert-Named 'Evening Tide' 'Play on the bar'
        Skip-Song
        Assert-Named 'Slow Water' 'the next one'
      }
    }
    Step 'the bar offers Up Next when a song was added' {
      & $in {
        Stop-AlbumQueue $server
        Add-OwnSong 'Slow Water'
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Start-Sleep -Seconds 1
        Save-Picture 'a song was added to the queue that has stopped' $MainWindow
        $button = Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'WaitingUpNextButton' -and -not $_.Current.BoundingRectangle.IsEmpty } | Select-Object -First 1
        Assert $button 'The bar has no Up Next, though the queue has two entries.'
        Press $button; Start-Sleep -Milliseconds 700
        $rows = Get-UpNext
        Write-Line "  Up Next: $($rows -join ' / ')"
        Assert ($rows -match 'Evening Tide$' -and $rows -match 'Slow Water$') 'The song is not in Up Next.'
      }
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'stopped-queue-later' {
  if (-not $StandIn) { Skip 'a queue that has stopped, after a private session and at the next start' $NoStandIn; return }
  Start-PanelReader
  try {
    $server = New-JellyfinServer -Refusing
    try {
      Step 'the file of a private session is not in History when it plays after the session' {
        Stop-AlbumQueue $server -Private
        Switch-PrivateTo $false
        Start-Stopped
        Wait-For 'the song' { (Find-Id 'TitleText' $MainWindow).Current.Name -match 'Evening Tide' } 15 | Out-Null
        Start-Sleep -Seconds 4
        Save-Picture 'the file of the session plays after it' $MainWindow
        $said = Get-PanelText (Read-Panel)
        $status = (Read-Panel).Status
        $unnamed = try { Assert-Unnamed 'the file of the session plays after it' 3; $true } catch { $false }
        Stop-Player
        $there = @((Read-History).Keys | Where-Object { $_ -like '*Evening Tide*' })
        $traces = (Get-Content (Join-Path $Profiles 'history.json') -Raw) -match 'Evening Tide'
        Write-Line "  the panel: $said; History has '$($there -join ', ')'"
        Assert ($status -eq 'Playing') 'It does not play.'
        Assert (-not $there -and -not $traces) 'The file is in History.'
        Assert $unnamed "The panel of Windows names it: $said"
      }
    } finally { Stop-Player; $server.Dispose() }
    $server = New-JellyfinServer -Refusing
    try {
      Step 'the queue that has stopped is there at the next start' {
        Stop-AlbumQueue $server
        Stop-Player
        foreach ($file in Get-ChildItem $Profiles -Filter 'queue-resume*.json') { Write-Line "  $($file.Name): $((Get-Content $file -Raw) -replace '\s+', ' ' -replace '[A-Z]:[^"]*\\', '')" }
        Start-Player
        Set-Size $MainWindow 1280 800
        Start-Sleep -Seconds 3
        Save-Picture 'the next start' $MainWindow
        $said = @(Find-All '*Evening Tide*' '' $MainWindow | ForEach-Object { $_.Current.Name })
        Write-Line "  the next start shows '$($said -join ' / ')'"
        Assert $said 'The file of the viewer is not there.'
      }
    } finally { Stop-Player; $server.Dispose() }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'jellyfin-refused-shuffle' {
  if (-not $StandIn) { Skip 'a refusal with Shuffle' $NoStandIn; return }
  Start-PanelReader
  try {
    Step 'with Shuffle a song that has been played does not come again after the refusal' {
      $done = $false
      foreach ($try in 1..6) {
        $server = New-JellyfinServer -Refusing
        try {
          Start-Album $server
          Open-HomePage
          foreach ($title in 'First Light', 'Slow Water', 'Evening Tide') { Add-OwnSong $title }
          [Desk]::SetForegroundWindow($MainWindow) | Out-Null
          Click (Find 'Open Now Playing' 'Text' $MainWindow); Start-Sleep -Seconds 1
          Assert (Open-UpNext) 'Up Next has not opened.'
          Press (Find-Id 'ShuffleButton' $MainWindow); Start-Sleep -Milliseconds 700
          Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700
          # Only a song of this computer has a cover here.
          $now = { Start-Sleep -Milliseconds 2000; $panel = Read-Panel; @{ Title = $panel.Title; Own = $panel.Picture -gt 0 } }
          $played = @(); $order = @('First Light')
          foreach ($step in 1..4) { # of the six; there is one more to come then
            Skip-Song
            $song = & $now
            $order += $song.Own ? "own $($song.Title)" : $song.Title
            if ($song.Own) { $played += $song.Title }
            elseif ($played.Count -in 1, 2) { $done = $true; break } # one of the album plays, and there are own ones before and after it
          }
          Write-Line "  try ${try}: $($order -join ' / ')"
          if (-not $done) { continue }
          Refuse-Album $server
          [Desk]::SetForegroundWindow($MainWindow) | Out-Null
          $after = @()
          foreach ($step in 1..(3 - $played.Count)) {
            $song = & $now
            Assert $song.Own "After the refusal comes '$($song.Title)', which is not of this computer."
            $after += $song.Title
            if ($step -lt 3 - $played.Count) { Skip-Song }
          }
          Write-Line "  played before the refusal: $($played -join ', '); after it: $($after -join ', ')"
          Save-Picture 'after the refusal, with Shuffle' $MainWindow
          Assert (-not ($after | Where-Object { $_ -in $played })) 'A song comes again.'
          break
        } finally { Stop-Player; $server.Dispose() }
      }
      Assert $done 'No order had a song of this computer before and after one of the album.'
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'jellyfin-refused-loading' {
  if (-not $StandIn) { Skip 'a refusal while a song loads' $NoStandIn; return }
  $server = New-JellyfinServer -Refusing
  try {
    Step 'the loading screen goes when the album is refused meanwhile' {
      New-Profile
      Start-Player
      Set-Size $MainWindow 1280 800
      $script:JellyfinBrowser = Open-JellyfinSignedIn $server
      Open-Row 'Records' $JellyfinBrowser
      Open-Row 'Evening Tide' $JellyfinBrowser
      Find 'First Light*' 'ListItem' $JellyfinBrowser | Out-Null
      $server.HoldFor = "^GET /Items/$(Get-Item32 301)/PlaybackInfo"
      $loads = { Find-All '' 'Text' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'LoadingName' -and -not $_.Current.BoundingRectangle.IsEmpty } | Select-Object -First 1 }
      Open-Row 'First Light' $JellyfinBrowser
      $name = Wait-For 'the loading screen' $loads 5
      Write-Line "  it loads '$($name.Current.Name)'"
      Refuse-Album $server
      Save-Picture 'refused while the song loads' -Screen
      Wait-For 'the loading screen to go' { -not (& $loads) } 4 | Out-Null
      $server.HoldFor = $null
      Start-Sleep -Seconds 3
      Save-Picture 'after the answer that came late' $MainWindow
      Assert (-not (& $loads)) 'It loads again.'
      Assert (-not (Test-Shown 'First Light' 'Text' $MainWindow)) 'The song is in the window.'
      Find 'Pick up where you left off*' 'Text' $MainWindow | Out-Null
    }
    Write-Calls $server
  } finally { $server.Dispose() }
}

# What the scenarios of the saved queue share. Dot-source it.
function Use-SavedQueue {
  $beforeClosing = $null
  $documents = { @(Get-ChildItem $Profiles -Filter 'queue-resume*.json' | ForEach-Object Name) -join ', ' }
  $list = Join-Path $Media 'saved-queue.m3u'
  '#EXTM3U', (Get-FilmPath $Films[1]), (Get-FilmPath $Films[3]) | Set-Content $list
  # A film with one more behind it and Repeat on, closed at a place of its own.
  $leave = {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @($list) $Films[1]
    Step-Forward 2
    $script:Left = & $shows
    Assert (Open-UpNext) 'Up Next has not opened.'
    Press (Find-Id 'RepeatButton' $MainWindow); Start-Sleep -Milliseconds 700
    [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
    $off = $Left.Repeat; $script:Left.Repeat = Get-Mark 'RepeatButton'
    Assert ((Get-Difference $off $Left.Repeat) -gt 0) 'Repeat is not on.'
    Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 500
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'Space' # else it plays on until it is closed
    Start-Sleep -Seconds 1
    $script:Left.Time = Get-PlayingTime
    if ($beforeClosing) { & $beforeClosing }
    Stop-Player
    Write-Line "  left: $($Left.Rows), at $($Left.Time) s; on disk: $(& $documents)"
    Assert (& $documents) 'No document was left.'
  }
  $shows = {
    $time = Get-PlayingTime
    Assert (Open-UpNext) 'There is no queue.'
    [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
    $rows = (Get-UpNext) -join ' / '; $repeat = Get-Mark 'RepeatButton'
    Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 500
    [pscustomobject]@{ Time = $time; Rows = $rows; Repeat = $repeat }
  }
  $assertBack = { param([string]$When)
    Set-Size $MainWindow 1280 800
    Find "$($Films[1])*" 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 2
    $now = & $shows
    Save-Picture $When $MainWindow
    Write-Line "  ${When}: $($now.Rows), at $($now.Time) s, Repeat differs by $(Get-Difference $Left.Repeat $now.Repeat); on disk: '$(& $documents)'"
    Assert ($now.Rows -eq $Left.Rows) 'The queue is another one.'
    Assert ([Math]::Abs($now.Time - $Left.Time) -le 2) 'The place is another one.'
    Assert ((Get-Difference $Left.Repeat $now.Repeat) -eq 0) 'Repeat is off.'
  }
  $assertNothing = { param([string]$When)
    Set-Size $MainWindow 1280 800
    Start-Sleep -Seconds 2
    Save-Picture $When $MainWindow
    Write-Line "  ${When}: on disk '$(& $documents)'"
    # With an empty History, Home welcomes the viewer.
    Assert ((Test-Shown 'Pick up where you left off*' 'Text' $MainWindow) -or (Test-Shown 'Welcome to OK Player' 'Text' $MainWindow)) 'It is not on Home.'
    Assert (-not (Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ChaptersButton' })) 'A film is open.'
  }
}

# The document of the queue is there until the disk of its film has answered, and gone before the film opens (#1650).
# The film is on a drive Q that leads to a computer that does not answer: Windows asks for it for some twenty seconds, once.
# After that it says no at once for a while, so each of these has a machine of its own. A path with the name of a computer
# is no good here: the core keeps none in a queue.
Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
public static class Drives
{
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool DefineDosDevice(uint flags, string name, string target);
    public static bool Point(string drive, string target) { return DefineDosDevice(9, drive, target); } // as it is, and nobody is told
    public static bool Remove(string drive) { return DefineDosDevice(2, drive, null); }
}
'@
function Connect-SilentDrive {
  Assert (-not [Environment]::GetLogicalDrives().Contains('Q:\')) 'This machine has a drive Q.'
  Assert ([Drives]::Point('Q:', '\Device\Mup\10.255.255.1\films')) 'The drive cannot be made.'
}
function Get-SilentAnswer { # how many seconds Windows needs to say that the film is not there
  $watch = [Diagnostics.Stopwatch]::StartNew(); [IO.File]::Exists('Q:\films\film.mkv') | Out-Null
  $watch.Elapsed.TotalSeconds
}
function Start-OnSilentDisk([string]$Film = 'Q:\films\film.mkv', [switch]$Refuses) { # with Refuses the disk says no at once
  & $leave
  $script:Document = (Get-ChildItem $Profiles -Filter 'queue-resume*.json' | Select-Object -First 1).FullName
  $script:Kept = Get-Content $Document -Raw
  $content = $Kept | ConvertFrom-Json -AsHashtable
  if ($Film) { $content.paths[$content.index] = $Film }
  $content | ConvertTo-Json -Depth 8 -Compress | Set-Content $Document -NoNewline
  if ($Film) { Assert ((Get-Content $Document -Raw).Contains(($Film | ConvertTo-Json))) 'The document has another film.' }
  if ($Refuses) { foreach ($turn in 1..4) { if ((Get-SilentAnswer) -lt 1) { break } } }
  $script:Asked = [Diagnostics.Stopwatch]::StartNew()
  Start-Player
}
function Assert-StillSilent([double]$Then) { # it has to be silent until then, or the step says nothing
  [IO.File]::Exists('Q:\films\film.mkv') | Out-Null
  Write-Line "  it was needed for $([Math]::Round($Then, 1)) s, and was silent for $([Math]::Round($Asked.Elapsed.TotalSeconds, 1)) s"
  Assert ($Asked.Elapsed.TotalSeconds -gt $Then + 1) 'The computer answered too soon.'
}

Scenario 'saved-queue' {
  if (-not $StandIn) { Skip 'the queue of the last start' $NoStandIn; return }
  . Use-SavedQueue
  Step 'the queue is back at the next start, and once the viewer has closed it, at none after that' {
    & $leave
    Start-Player
    & $assertBack 'the next start'
    Assert (-not (& $documents)) 'The document is still there while the film is open.'
    Close-Media
    Stop-Player
    foreach ($start in 'the start after it was closed', 'one more start') {
      Start-Player
      & $assertNothing $start
      Stop-Player
    }
  }
  Step 'a player that is closed as soon as it opens costs no queue' {
    & $leave
    foreach ($wait in 0, 300, 1200) {
      $script:Player = [Diagnostics.Process]::Start($App)
      $window = Wait-For 'the window of the player' { Get-AppWindows | Select-Object -First 1 } 60
      Start-Sleep -Milliseconds $wait
      [Desk]::PostMessage($window, 0x10, 0, 0) | Out-Null
      Assert ($Player.WaitForExit(15000)) 'It did not end.'
      Write-Line "  closed after $wait ms, code $($Player.ExitCode); on disk: '$(& $documents)'"
      Assert (& $documents) 'The document is gone.'
    }
    Start-Player
    & $assertBack 'the start after three short ones'
  }
  Step 'a file that is opened from Explorer replaces the queue, also for the next start' {
    & $leave
    Start-Player @((Get-FilmPath $Films[4]))
    Set-Size $MainWindow 1280 800
    Find "$($Films[4])*" 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 2
    Close-Media
    Stop-Player
    Start-Player
    & $assertNothing 'the start after the file'
  }
  Step 'a queue that is open in a private session, and the player is closed in it, does not come back' {
    & $leave
    Start-Player
    Set-Size $MainWindow 1280 800
    Find "$($Films[1])*" 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 1
    Switch-PrivateTo $true -Playing
    Stop-Player
    Start-Player
    & $assertNothing 'the start after the session'
  }
  # The next steps write the document themselves, so first: one that is written like that is a good one.
  Step 'a document that is written again as it was brings the queue back' {
    Start-OnSilentDisk ''
    & $assertBack 'the start'
    Stop-Player
  }
  Step 'a queue whose drive is not connected is there again once it is' {
    Assert (-not [Environment]::GetLogicalDrives().Contains('Q:\')) 'This machine has a drive Q.'
    Start-OnSilentDisk
    Start-Sleep -Seconds 2
    Stop-Player
    $there = & $documents
    Write-Line "  on disk: '$there'"
    Assert $there 'The document is gone.'
    $Kept | Set-Content $Document -NoNewline # the drive is back
    Start-Player
    & $assertBack 'the start with the drive'
    Stop-Player
  }
  Step 'a queue whose film was deleted does not come back' {
    Start-OnSilentDisk (Join-Path $Media 'Films\deleted.mkv')
    & $assertNothing 'the start without the film'
    Stop-Player
    $there = & $documents
    Write-Line "  on disk: '$there'"
    Assert (-not $there) 'The document is still there.'
  }
  # As a virus scanner or a backup does: it reads the document, and nobody may move or delete it meanwhile.
  foreach ($long in $false, $true) {
    Step "a document that another program holds $($long ? 'all the time' : 'for a moment') at the start costs no queue" {
      & $leave
      $file = Get-ChildItem $Profiles -Filter 'queue-resume*.json' | Select-Object -First 1
      $holds = [IO.File]::Open($file.FullName, 'Open', 'Read', 'Read')
      try {
        if (-not $long) {
          $script:Player = [Diagnostics.Process]::Start($App)
          Start-Sleep -Milliseconds 100
          $holds.Dispose()
          $script:MainWindow = Wait-For 'the window of the player' { Get-AppWindows | Select-Object -First 1 } 60
          & $assertBack 'the start'
          return
        }
        Start-Player
        Set-Size $MainWindow 1280 800
        Start-Sleep -Seconds 2
        Assert (-not $Player.HasExited) 'The player ended.'
        Save-Picture 'the document is held' $MainWindow
        Write-Line "  the document is held; on Home: $(Test-Shown 'Pick up where you left off*' 'Text' $MainWindow)"
      } finally { $holds.Dispose() }
      Stop-Player
      Write-Line "  after the end: '$(& $documents)'"
      Start-Player
      & $assertBack 'the start after it was let go'
    }
  }
}

# The disk of the last queue is silent, so nobody has seen that queue when the private session begins. The folder of the film
# cannot be listed, so the film has no queue of its own when a song parks it, and gets a new one when it comes back (#1678).
Scenario 'silent-disk-session' {
  if (-not $StandIn) { Skip 'a film of a private session is brought back over a queue that nobody has seen' $NoStandIn; return }
  . Use-SavedQueue
  Connect-SilentDrive
  $folder = Join-Path $Media 'not listed'
  $film = Join-Path $folder 'Hidden Harbor.mkv'
  New-Item -ItemType Directory -Force $folder | Out-Null
  Copy-Item (Get-FilmPath $Films[0]) $film
  $me = [Security.Principal.WindowsIdentity]::GetCurrent().Name
  try {
    Step 'a film of a private session that is brought back after it costs no queue that nobody has seen' {
      icacls $folder /deny "${me}:(RD)" | Out-Null
      $listed = try { [IO.Directory]::GetFiles($folder).Count } catch { -1 }
      Assert ($listed -eq -1 -and [IO.File]::Exists($film)) "The folder can be listed ($listed files)."
      Start-OnSilentDisk
      Set-Size $MainWindow 1280 800
      Switch-PrivateTo $true
      Assert-StillSilent $Asked.Elapsed.TotalSeconds # from here on nobody asks for the queue any more
      Assert (& $documents) 'The document went with the start of the session.'
      Open-InPlayer @($film) 'Hidden Harbor'
      Save-Picture 'the film in the private session' $MainWindow
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Get-PlayingTime | Out-Null # the bars are shown for it
      Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700
      $music = Open-Other 'Music'
      Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
      (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
      Press (Find 'Play First Light' 'Button' $music)
      Start-Sleep -Seconds 3
      Close-Window $music
      $onHome = Test-Shown 'Pick up where you left off*' 'Text' $MainWindow
      Switch-PrivateTo $false -Playing:(-not $onHome)
      Write-Line "  after the session, on disk: '$(& $documents)'"
      Assert (& $documents) 'The document went with the end of the session.'
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300
      if (-not $onHome) { Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700 }
      Save-Picture 'the song over the film' $MainWindow
      Press (Find-Id 'ParkedButton' $MainWindow)
      Find 'Hidden Harbor*' 'Text' $MainWindow -Seconds 15 | Out-Null
      Start-Sleep -Seconds 2
      Save-Picture 'the film is back' $MainWindow
      Write-Line "  the film is back, on disk: '$(& $documents)'"
      Close-Media
      Stop-Player
      $there = & $documents
      Write-Line "  after the player was closed, on disk: '$there'"
      Assert $there 'The queue of the last start is gone.'
      $Kept | Set-Content $Document -NoNewline # the disk is back
      Start-Player
      & $assertBack 'the start with the disk'
      Stop-Player
    }
  } finally { icacls $folder /remove:d $me | Out-Null }
}

Scenario 'silent-disk' {
  if (-not $StandIn) { Skip 'a queue whose disk is silent' $NoStandIn; return }
  . Use-SavedQueue
  Connect-SilentDrive
  Step 'a queue whose disk is silent is there again once the disk answers' {
    Start-OnSilentDisk
    Stop-Player
    $then = $Asked.Elapsed.TotalSeconds; $there = & $documents
    Write-Line "  on disk: '$there'"
    Assert-StillSilent $then
    Assert $there 'The document is gone.'
    $Kept | Set-Content $Document -NoNewline # the disk is back
    Start-Player
    & $assertBack 'the start with the disk'
    Stop-Player
  }
  # Once Windows knows that this network is away, it says so at once, but only for some seconds. When it still does after the
  # player has gone, it did so all the while. Otherwise the player may have waited, as in the step before: that says nothing.
  Step 'a queue whose disk is away is there again once the disk is back' {
    foreach ($turn in 1..3) {
      Start-OnSilentDisk -Refuses
      Start-Sleep -Seconds 2
      Stop-Player
      $there = & $documents
      $answer = Get-SilentAnswer
      Write-Line "  the answer takes $([Math]::Round($answer, 1)) s; on disk: '$there'"
      if ($answer -lt 1) { break }
      $Kept | Set-Content $Document -NoNewline
    }
    Assert ($answer -lt 1) 'The disk was silent, it did not say no.'
    Assert $there 'The document is gone.'
    $Kept | Set-Content $Document -NoNewline
    Start-Player
    & $assertBack 'the start with the disk back'
  }
}
Scenario 'share-queue' {
  . Use-SavedQueue
  foreach ($all in $true, $false) {
    Step "a queue $($all ? 'from a network share' : 'with one file from a network share') is back at the next start" {
      $share = { param([string]$Path) '\\localhost\' + $Path[0] + '$' + $Path.Substring(2) }
      $one = & $share (Get-FilmPath $Films[1]); $two = & $share (Get-FilmPath $Films[3])
      Assert (Test-Path $one) "There is no share: $one."
      '#EXTM3U', ($all ? $one : (Get-FilmPath $Films[1])), $two | Set-Content $list
      & $leave
      Start-Player
      & $assertBack 'the next start'
      Stop-Player
    }
  }
  Step 'a queue whose share goes away before the player is closed is back once the share is' {
    $folder = Split-Path (Get-FilmPath $Films[1])
    $connect = { New-SmbShare -Name 'okp-films' -Path $folder -ReadAccess (whoami) | Out-Null }
    & $connect
    try {
      $one = "\\localhost\okp-films\$(Split-Path (Get-FilmPath $Films[1]) -Leaf)"
      Assert (Test-Path $one) "There is no share: $one."
      '#EXTM3U', $one, (Get-FilmPath $Films[3]) | Set-Content $list
      $beforeClosing = { Remove-SmbShare -Name 'okp-films' -Force; Assert (-not (Test-Path $one)) 'The share is still there.' }
      & $leave
      $beforeClosing = $null
      Start-Player
      Start-Sleep -Seconds 2
      Stop-Player
      Write-Line "  after a start without the share, on disk: '$(& $documents)'"
      & $connect
      Assert (Test-Path $one) 'The share has not come back.'
      Start-Player
      & $assertBack 'the start with the share back'
      Stop-Player
    } finally { Remove-SmbShare -Name 'okp-films' -Force -ErrorAction Ignore }
  }
}
# As other programs write one: C:/films/a.mkv, //server/share/a.mkv, a line that begins at its folder, and an address (#1680).
Scenario 'other-slashes' {
  $server = [FakeServer]::new()
  $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
  $list = Join-Path $Media 'other-slashes.m3u'
  $slash = { param([string]$Path) $Path.Replace('\', '/') }
  $third = Get-FilmPath $Films[1]
  '#EXTM3U', (& $slash (Get-FilmPath $Films[3])), (& $slash ('\\localhost\' + $third[0] + '$' + $third.Substring(2))),
    [IO.Path]::GetRelativePath($Media, (Get-FilmPath $Films[2])), "http://127.0.0.1:$($server.Port)/film.mkv" | Set-Content $list
  $titles = { Assert (Open-UpNext) 'There is no queue.'; [Desk]::Move(200, 200); Start-Sleep -Milliseconds 500; $all = (Get-UpNext) -join ' / '
    Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 500; $all }
  $go = { param([string]$Key, [string]$Film)
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key $Key
    Find "$Film*" 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 2
    $now = & $titles
    Write-Line "  ${Key}: $Film, of $now"
    Assert ($now -eq $script:Listed) 'The list is another one.'
  }
  try {
    Step 'Next and Previous stay in the list' {
      New-Profile
      Start-Player
      Set-Size $MainWindow 1280 800
      Open-InPlayer @($list) $Films[3]
      $script:Listed = & $titles
      Write-Line "  the list: $Listed"
      Assert ($Listed.StartsWith("$($Films[3]) / $($Films[1]) / $($Films[2]) / ")) 'It is another list.'
      & $go 'PageDown' $Films[1]
      & $go 'PageDown' $Films[2]
      & $go 'PageUp' $Films[1]
      Save-Picture 'the list after Next and Previous' $MainWindow
    }
    Step 'the next start brings the list back' {
      Step-Forward 2
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'Space'
      Start-Sleep -Seconds 1
      $time = Get-PlayingTime
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Find "$($Films[1])*" 'Text' $MainWindow -Seconds 15 | Out-Null
      Start-Sleep -Seconds 2
      $now = & $titles; $then = Get-PlayingTime
      Write-Line "  the next start: $now, at $then s and not $time s"
      Assert ($now -eq $script:Listed) 'The list is another one.'
      Assert ([Math]::Abs($then - $time) -le 2) 'The place is another one.'
      Stop-Player
    }
  } finally { $server.Dispose() }
}
Scenario 'silent-disk-clear' {
  if (-not $StandIn) { Skip 'a queue whose disk is silent, and Clear history' $NoStandIn; return }
  . Use-SavedQueue
  Connect-SilentDrive
  Step 'while the disk is silent, a private session is switched on and off and History is cleared: no queue comes back' {
    Start-OnSilentDisk
    $settings = Open-YouTubeSettings
    $button = Find 'Clear watch history…' 'Button' $settings
    Show-Element $button
    foreach ($turn in 1..2) { Switch-Private }
    [Desk]::SetForegroundWindow($settings) | Out-Null
    Press $button
    Press (Find 'Clear' 'Button' $settings)
    Find 'Cleared * items' 'Text' $settings | Out-Null
    Stop-Player
    $then = $Asked.Elapsed.TotalSeconds; $there = & $documents
    Write-Line "  on disk: '$there'"
    Assert-StillSilent $then
    if ($there) { $Kept | Set-Content $Document -NoNewline } # as it would come with the disk back
    Start-Player
    & $assertNothing 'the start after Clear'
    Assert (-not $there) 'The document outlived Clear.'
  }
}
Scenario 'silent-disk-trash' {
  if (-not $StandIn) { Skip 'a queue whose disk is silent, and Move to Trash' $NoStandIn; return }
  . Use-SavedQueue
  Connect-SilentDrive
  '#EXTM3U', (Get-FilmPath $Films[1]), (Get-FilmPath $Films[2]), (Get-FilmPath $Films[3]) | Set-Content $list
  Step 'while the disk is silent, a later film of the queue is moved to the Trash: the queue comes back without it' {
    Start-OnSilentDisk
    Press (Find 'History' 'Button' $MainWindow)
    $more = Find "More, $($Films[3])" 'Button' $MainWindow
    $more.SetFocus()
    Press $more
    Press (Find 'Move to Trash…' 'MenuItem')
    Press (Find 'Move to Trash' 'Button')
    Find 'Moved to Trash and removed from history' 'Text' | Out-Null
    Assert (-not (Test-Path (Get-FilmPath $Films[3]))) 'The film is still in its folder.'
    Stop-Player
    $then = $Asked.Elapsed.TotalSeconds; $there = & $documents
    Write-Line "  on disk: '$there'"
    Assert-StillSilent $then
    Assert $there 'The document is gone.'
    # The disk is back. The rest of the document stays as the player has left it.
    $content = Get-Content $Document -Raw | ConvertFrom-Json -AsHashtable
    Write-Line "  rows on disk: $(($content.paths | ForEach-Object { Split-Path $_ -Leaf }) -join ' / ')"
    $content.paths[$content.index] = Get-FilmPath $Films[1]
    $content | ConvertTo-Json -Depth 8 -Compress | Set-Content $Document -NoNewline
    $script:Left.Rows = "$($Films[1]) / $($Films[2])"
    Start-Player
    & $assertBack 'the start with the disk back'
  }
}

Scenario 'tracks-after-restart' {
  if (-not $StandIn) { Skip 'the tracks of the next episode after a restart' $NoStandIn; return }
  $mark = [char]0x2713
  $all = { "the sound '$(Get-Tracks 'Audio')', the subtitles '$(Get-Tracks 'Subtitles')'" }
  Step 'the episode after one that is chosen on Home after a restart has its tracks' {
    New-Profile
    $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Season')
    foreach ($number in 3, 4) { Copy-Item (Get-FilmPath $Films[0]) (Join-Path $folder "Tidewater S01E0$number.mkv") -Force }
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @((Join-Path $folder 'Tidewater S01E03.mkv')) 'Tidewater S01E03'
    Get-Tracks 'Audio' 'fra'
    Get-Tracks 'Subtitles' 'Off'
    Step-Forward 2
    $chosen = & $all
    Write-Line "  the third episode: $chosen"
    Assert ($chosen -match "$mark\s+fra" -and $chosen -notmatch "subtitles '[^']*$mark") 'The tracks were not chosen.'
    Close-Media # else the next start opens it by itself
    Stop-Player
    Start-Player
    Set-Size $MainWindow 1280 800
    Start-Sleep -Seconds 2
    Save-Picture 'the next start' $MainWindow
    $card = Wait-For 'its card' { Find-All '*Tidewater*' 'Button' $MainWindow | Where-Object { $_.Current.Name -notlike 'More*' } | Select-Object -First 1 } 10
    Write-Line "  the card: '$($card.Current.Name)'"
    Press $card
    Find 'Tidewater S01E03*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $third = & $all
    Write-Line "  the third episode after the restart: $third"
    Assert ($third -eq $chosen) 'The third episode has lost its tracks.'
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Tidewater S01E04*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $fourth = & $all
    Write-Line "  the fourth episode: $fourth"
    Save-Picture 'the fourth episode' $MainWindow
    Assert ($fourth -eq $chosen) 'The fourth episode has other tracks.'
  }
  Step 'an episode that History knows has its own tracks, and the one after it those chosen by hand' {
    New-Profile
    $folder = Join-Path $Media 'Season'
    $next = Join-Path $folder 'Tidewater S01E04.mkv'
    Copy-Item (Get-FilmPath $Films[0]) (Join-Path $folder 'Tidewater S01E05.mkv') -Force
    $file = Join-Path $Profiles 'history.json'
    $history = Get-Content $file -Raw | ConvertFrom-Json -AsHashtable
    $history[$next] = [ordered]@{ Position = 30; Duration = 600; Finished = $false; LastOpenedUtc = [DateTime]::UtcNow.AddDays(-2).ToString('o'); Title = 'Tidewater S01E04'
      AudioId = 1; SubtitleId = 1; Bookmarks = @(); UserChapters = @() }
    $history | ConvertTo-Json -Depth 6 | Set-Content $file
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @((Join-Path $folder 'Tidewater S01E03.mkv')) 'Tidewater S01E03'
    Get-Tracks 'Audio' 'fra'
    Get-Tracks 'Subtitles' 'Off'
    $chosen = & $all
    Write-Line "  the third episode: $chosen"
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Tidewater S01E04*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $fourth = & $all
    Write-Line "  the fourth episode, for which History has the first ones: $fourth"
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Tidewater S01E05*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $fifth = & $all
    Write-Line "  the fifth episode: $fifth"
    Assert ($chosen -match "$mark\s+fra" -and $chosen -notmatch "subtitles '[^']*$mark") 'The tracks were not chosen.'
    Assert ($fourth -match "sound '$mark\s+eng" -and $fourth -match "subtitles '$mark\s+eng") 'The fourth episode has not the tracks of History.'
    Assert ($fifth -eq $chosen) 'The fifth episode has not the tracks that were chosen by hand.'
  }
}

# The delay of the subtitles and the A-B loop belong to one film (#1641).
Scenario 'film-choices' {
  if (-not $StandIn) { Skip 'the delay and the A-B loop of a film' $NoStandIn; return }
  $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Two films')
  foreach ($name in 'First film', 'Second film') { Copy-Item (Get-FilmPath $Films[0]) (Join-Path $folder "$name.mkv") -Force }
  $begin = {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @((Join-Path $folder 'First film.mkv')) 'First film'
  }
  $cleared = 'A*B loop cleared'
  Step 'the delay of the subtitles ends with its film' {
    & $begin
    Write-Line "  the first film: $(Get-SubtitleDelay '700') ms"
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Second film*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 2
    $delay = Get-SubtitleDelay
    Write-Line "  the second film: $delay ms"
    Assert ($delay -match '^\+?0$') "The second film has a delay of $delay ms."
  }
  Step 'the A-B loop ends with its film' {
    & $begin
    $end = Set-Loop
    Assert (Test-Loop $end) 'The first film does not loop.'
    Send-Key 'PageDown'
    Find 'Second film*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 4
    Assert (-not (Test-Loop $end)) 'The second film loops.'
  }
  Step 'a film that comes back from under a song has both' {
    & $begin
    Get-SubtitleDelay '700' | Out-Null
    $end = Set-Loop
    Open-HomePage
    $music = Open-Other 'Music'
    (Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
    Press (Find 'Play Slow Water' 'Button' $music)
    Start-Sleep -Seconds 3
    Close-Window $music
    Open-HomePage
    $back = Find-Id 'ParkedButton' $MainWindow
    Write-Line "  '$($back.Current.Name)'"
    Press $back
    Find 'First film*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 2
    $delay = Get-SubtitleDelay
    Write-Line "  the film again: $delay ms"
    Save-Picture 'the film from under a song' $MainWindow
    Send-Key 'Space'; Start-Sleep -Milliseconds 700
    $one = Get-PlayingTime; Start-Sleep -Seconds 2; $two = Get-PlayingTime
    if ($one -eq $two) { Send-Key 'Space' }
    Assert ($delay -match '700') "Its delay is $delay ms."
    Assert (Test-Loop $end) 'It does not loop.'
  }
  Step 'a file that cannot be played after a loop is named as that' {
    & $begin
    Set-Loop | Out-Null
    $broken = Join-Path $Media 'Broken.mkv'
    'This is no film.' * 400 | Set-Content $broken
    $start = [Diagnostics.ProcessStartInfo]::new($App); $start.ArgumentList.Add($broken); $start.UseShellExecute = $false
    [Diagnostics.Process]::Start($start) | Out-Null
    $said = Read-Messages 8
    Write-Line "  it says '$($said -join ' / ')'"
    Assert ($said -like "Couldn*t play this file") 'It does not say that the file cannot be played.'
    Assert (-not ($said -like $cleared)) 'It says that the loop was cleared.'
  }
  Step 'closing a film with a loop says nothing of the loop' {
    & $begin
    Set-Loop | Out-Null
    Start-Sleep -Seconds 5 # its message goes
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'X'
    $said = Read-Messages 3
    Write-Line "  it says '$($said -join ' / ')'"
    Assert (-not $said) 'It says something of the loop.'
  }
}

# A Jellyfin film of a queue that came back waits through a private session (#1641).
Scenario 'jellyfin-film-waits' {
  if (-not $StandIn) { Skip 'a Jellyfin film that waits through a private session' $NoStandIn; return }
  $waits = 'You stopped in a Jellyfin title'
  foreach ($gone in $false, $true) {
    $server = New-JellyfinServer -Playable
    try {
      Step "a film with a delay and a loop has them after a private session$($gone ? ', when the server gives it at the second attempt' : '')" {
        New-Profile
        Start-Player
        Set-Size $MainWindow 1280 800
        $window = Open-JellyfinSignedIn $server
        Open-Row 'Harbour Bell' $window
        Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
        Start-Sleep -Seconds 4
        Stop-Player
        Start-Player
        Set-Size $MainWindow 1280 800
        Find $waits 'Text' $MainWindow | Out-Null
        $window = Open-JellyfinSignedIn $server
        Close-Window $window
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Wait-Gone $waits 'Text' 15
        Start-Sleep -Seconds 2
        Send-Key 'Space'; Start-Sleep -Seconds 2
        Get-SubtitleDelay '700' | Out-Null
        $end = Set-Loop
        Switch-Private -Playing
        Start-Sleep -Seconds 2
        Save-Picture 'the film in a private session' $MainWindow
        $file = "^GET /(Items\?ids=$(Get-Item32 110)|Items/$(Get-Item32 110)/PlaybackInfo|Videos/$(Get-Item32 110)/)"
        if ($gone) { $server.Refuse($file) }
        if (Test-Shown 'Pick up where you left off*' 'Text' $MainWindow) { Switch-Private } else { Switch-Private -Playing }
        Start-Sleep -Seconds 4
        Save-Picture "after the session$($gone ? ', refused' : '')" $MainWindow
        if ($gone) {
          Find $waits 'Text' $MainWindow | Out-Null
          Write-Line "  it waits: '$((Find-Id 'WaitingReason' $MainWindow).Current.Name)'"
          $server.Allow()
          Press (Find 'Retry' 'Button' $MainWindow)
        }
        Wait-Gone $waits 'Text' 15
        Start-Sleep -Seconds 3
        $delay = Get-SubtitleDelay
        Write-Line "  the film after it: $delay ms"
        Save-Picture "the film again$($gone ? ', at the second attempt' : '')" $MainWindow
        $one = Get-PlayingTime; Start-Sleep -Seconds 2; $two = Get-PlayingTime
        if ($one -eq $two) { [Desk]::SetForegroundWindow($MainWindow) | Out-Null; Send-Key 'Space' }
        $loops = Test-Loop $end
        Start-Sleep -Seconds 3
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        Send-Key 'X'
        $said = Read-Messages 3
        Write-Line "  when it is closed it says '$($said -join ' / ')'"
        Assert ($delay -match '700') "Its delay is $delay ms."
        Assert $loops 'It does not loop.'
        Assert (-not ($said -match 'loop')) 'It says something of the loop when it is closed.'
      }
      Write-Calls $server
    } finally { Stop-Player; $server.Dispose() }
  }
}

Scenario 'second-subtitles' {
  if (-not $StandIn) { Skip 'the second subtitles of the next episode' $NoStandIn; return }
  Step 'the second subtitles go on in an episode that History knows' {
    New-Profile
    $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Second')
    foreach ($number in 1, 2) { Copy-Item (Get-FilmPath $Films[0]) (Join-Path $folder "Marsh S01E0$number.mkv") -Force }
    $file = Join-Path $Profiles 'history.json'
    $history = Get-Content $file -Raw | ConvertFrom-Json -AsHashtable
    $history[(Join-Path $folder 'Marsh S01E02.mkv')] = [ordered]@{ Position = 30; Duration = 600; Finished = $false; LastOpenedUtc = [DateTime]::UtcNow.AddDays(-2).ToString('o'); Title = 'Marsh S01E02'
      AudioId = 1; SubtitleId = 1; Bookmarks = @(); UserChapters = @() }
    $history | ConvertTo-Json -Depth 6 | Set-Content $file
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @((Join-Path $folder 'Marsh S01E01.mkv')) 'Marsh S01E01'
    Get-SecondSubtitles 'fra'
    $first = Get-SecondSubtitles
    Write-Line "  the first episode: '$(Get-Tracks 'Subtitles')', and below '$first'"
    Assert ($first -match "$([char]0x2713)\s+fra") 'They were not chosen.'
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Marsh S01E02*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $second = Get-SecondSubtitles
    Write-Line "  the second episode: '$(Get-Tracks 'Subtitles')', and below '$second'"
    Assert ($second -eq $first) 'The second episode has other second subtitles.'
  }
}

# The button for Up Next on the bar of a queue that waits follows the queue (#1646).
Scenario 'waiting-bar-button' {
  if (-not $StandIn) { Skip 'Up Next on the bar of a queue that waits' $NoStandIn; return }
  $has = { [bool](Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'WaitingUpNextButton' -and -not $_.Current.BoundingRectangle.IsEmpty }) }
  $server = New-JellyfinServer -Refusing
  try {
    Step 'the button is there while a queue that has stopped has more than one entry' {
      Stop-AlbumQueue $server -OnHome
      Assert (-not (& $has)) 'It is there for one entry.'
      Add-OwnSong 'Slow Water'
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Save-Picture 'after Add to Queue' $MainWindow
      Assert (& $has) 'It is not there after Add to Queue.'
      Press (Find-Id 'WaitingUpNextButton' $MainWindow); Start-Sleep -Milliseconds 700
      Write-Line "  Up Next: $((Get-UpNext) -join ' / ')"
      Press (Find-All 'Queue actions' 'Button' $MainWindow | Sort-Object { $_.Current.BoundingRectangle.Y } | Select-Object -Last 1)
      Press (Find 'Remove from queue' 'MenuItem'); Start-Sleep -Seconds 1
      Save-Picture 'after the row was removed' $MainWindow
      Assert (-not (& $has)) 'It stays when the row is removed.'
      Press (Find 'More actions, Slow Water' 'Button' $MainWindow)
      Press (Find 'Play Next' 'MenuItem')
      $said = Find "$([char]0x201C)Slow Water$([char]0x201D)*" 'Text' $MainWindow
      Write-Line "  '$($said.Current.Name)'"
      Start-Sleep -Milliseconds 500
      Save-Picture 'after Play Next on Home' $MainWindow
      Assert (& $has) 'It is not there after Play Next on Home.'
      if (-not (Test-UpNext)) { Press (Find-Id 'WaitingUpNextButton' $MainWindow); Start-Sleep -Milliseconds 700 }
      Press (Find-Id 'QueueFilesButton' $MainWindow)
      Press (Find 'Clear queue' 'MenuItem'); Start-Sleep -Seconds 1
      Save-Picture 'after Clear' $MainWindow
      Assert (-not (& $has)) 'It stays after Clear.'
    }
  } finally { Stop-Player; $server.Dispose() }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    Step 'it comes for a YouTube video that waits alone when another one is added' {
      New-Profile
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
      Save-YtDlp $server.Port 300
      Start-Player
      Open-InPlayer @('https://www.youtube.com/watch?v=uicheck0002') 'The page of uicheck0002'
      Start-Sleep -Seconds 3
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1280 800
      Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
      Assert (-not (& $has)) 'It is there for one entry.'
      (Find "$($Films[1])*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
      Press (Find 'Play Next' 'MenuItem')
      Find "$([char]0x201C)$($Films[1])$([char]0x201D) plays next*" 'Text' $MainWindow | Out-Null
      Start-Sleep -Milliseconds 500
      Save-Picture 'another video was added to the one that waits' $MainWindow
      Assert (& $has) 'It is not there after Play Next.'
      Press (Find-Id 'WaitingUpNextButton' $MainWindow); Start-Sleep -Milliseconds 700
      Write-Line "  Up Next: $((Get-UpNext) -join ' / ')"
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

# What the panel of Windows says of a queue that has stopped (#1646).
Scenario 'stopped-queue-panel' {
  if (-not $StandIn) { Skip 'the panel of Windows and a queue that has stopped' $NoStandIn; return }
  Start-PanelReader
  try {
    foreach ($private in $false, $true) {
      $server = New-JellyfinServer -Refusing
      try {
        Step ($private ? 'the panel is not there for a private queue that has stopped' : 'the panel names the entry where the queue stands, and its Play starts it') {
          Stop-AlbumQueue $server -Private:$private
          Start-Sleep -Seconds 1
          $said = Read-Panel
          Write-Line "  the panel: $(Get-PanelText $said)"
          if (-not $private) {
            Assert ($said.Title -match 'Evening Tide$') 'It does not name the entry.'
            Assert (Read-Panel 'play').Taken 'Play was not taken.'
            Assert-Named 'Evening Tide' 'its Play'
            Assert ($script:Read.Status -eq 'Playing') 'It does not play.'
            return
          }
          Switch-PrivateTo $false
          Start-Sleep -Seconds 1
          $after = Read-Panel
          Write-Line "  after the session: $(Get-PanelText $after)"
          Start-Stopped
          Wait-For 'the song' { (Find-Id 'TitleText' $MainWindow).Current.Name -match 'Evening Tide' } 15 | Out-Null
          Start-Sleep -Seconds 2
          Assert-Unnamed 'Play on the bar' 2
          Assert ($said.Error -like 'no session*') 'The panel is there in the session.'
          Assert ($after.Error -like 'no session*') 'The panel is there after the session.'
        }
      } finally { Stop-Player; $server.Dispose() }
    }
  } finally { if (-not $Panel.HasExited) { $Panel.Kill() } }
}

Scenario 'jellyfin-song-private' {
  if (-not $StandIn) { Skip 'an album and a private session' $NoStandIn; return }
  Start-PanelReader
  $server = New-JellyfinServer -Refusing
  try {
    Step 'an album stops with a reason when a private session begins' {
      New-Profile
      Start-Player
      Set-Size $MainWindow 1280 800
      $window = Open-JellyfinSignedIn $server
      Open-Row 'Records' $window
      Open-Row 'Evening Tide' $window
      Open-Row 'First Light' $window
      Assert-Named 'First Light' 'chosen'
      Close-Window $window
      Switch-Private -Playing
      $watch = [Diagnostics.Stopwatch]::StartNew()
      try { $said = Find 'This title stopped:*' 'Text' $MainWindow -Seconds 40 }
      finally { Save-Picture 'the album in a private session' $MainWindow; $read = Read-Panel; Write-Line "  after $([int]$watch.Elapsed.TotalSeconds) s the panel says $(Get-PanelText $read)" }
      Write-Line "  '$($said.Current.Name)', the song is at $(Get-PlayingTime) s"
      Assert ($read.Status -ne 'Playing') 'It plays.'
    }
    Write-Calls $server
  } finally { $server.Dispose(); if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# The tracks that were chosen belong to one film (#1625).
# Tracks that are chosen in a private session go on in its queue, and end when the viewer goes on outside of it (#1675).
Scenario 'private-tracks' {
  if (-not $StandIn) { Skip 'tracks that were chosen in a private session' $NoStandIn; return }
  $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Two episodes')
  $one, $two = foreach ($number in 1, 2) { Join-Path $folder "Lighthouse S01E0$number.mkv" }
  foreach ($file in $one, $two) { Copy-Item (Get-FilmPath $Films[0]) $file -Force }
  $all = { "the sound '$(Get-Tracks 'Audio')', the subtitles '$(Get-Tracks 'Subtitles')'" }
  # The first episode leads Home. Its button chooses it: 'Resume', or 'Return to video' while it plays. The way back from a
  # song is another button.
  $begin = {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @($one) 'Lighthouse S01E01'
    $script:Own = & $all
    Step-Forward 2
    Close-Media
    Switch-PrivateTo $true
    Press (Find 'Resume, Lighthouse S01E01' 'Button' $MainWindow)
    Find 'Lighthouse S01E01*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
  }
  $choose = {
    Get-Tracks 'Audio' 'fra' | Out-Null
    Get-Tracks 'Subtitles' 'Off' | Out-Null
    $script:Chosen = & $all
    Write-Line "  by itself: $Own; chosen: $Chosen"
    Assert ($Chosen -ne $Own) 'No other tracks were chosen.'
  }
  $next = {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Lighthouse S01E02*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    & $all
  }
  Step 'the next episode has its own tracks once the first one is chosen after the session, and so says History' {
    & $begin
    & $choose
    Switch-PrivateTo $false -Playing
    Open-HomePage
    Press (Find 'Return to video, Lighthouse S01E01' 'Button' $MainWindow)
    Start-Sleep -Seconds 1
    $second = & $next
    Write-Line "  the next episode: $second"
    Save-Picture 'the next episode' $MainWindow
    Step-Forward 2
    Close-Media
    $entry = (Read-History)[$two]
    Assert $entry 'The next episode is not in History.'
    Write-Line "  in History: the sound $($entry.AudioId), the subtitles $($entry.SubtitleId)"
    Assert ($second -eq $Own) 'The next episode goes on with the tracks of the session.'
    Assert ($entry.SubtitleId -ne -1 -and $entry.AudioId -ne 2) 'The tracks of the session are in History.'
  }
  Step 'tracks that are chosen after the session go on' {
    & $begin
    Switch-PrivateTo $false -Playing
    & $choose
    Open-HomePage
    Press (Find 'Return to video, Lighthouse S01E01' 'Button' $MainWindow)
    Start-Sleep -Seconds 1
    $second = & $next
    Write-Line "  the next episode: $second"
    Assert ($second -eq $Chosen) 'The next episode has lost what was chosen after the session.'
  }
  Step 'a film that a song has parked in the session opens anew when it is chosen after that' {
    & $begin
    & $choose
    Get-SubtitleDelay '700' | Out-Null
    Open-HomePage
    $music = Open-Other 'Music'
    (Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
    Press (Find 'Play Slow Water' 'Button' $music)
    Start-Sleep -Seconds 3
    Close-Window $music
    $onHome = Test-Shown 'Pick up where you left off*' 'Text' $MainWindow
    Switch-PrivateTo $false -Playing:(-not $onHome)
    if (-not $onHome) { Open-HomePage }
    Press (Find 'Resume, Lighthouse S01E01' 'Button' $MainWindow)
    Find 'Lighthouse S01E01*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $again = & $all
    $delay = Get-SubtitleDelay
    Write-Line "  the film again: $again, a delay of $delay ms"
    Save-Picture 'the film from under the song' $MainWindow
    Assert ($again -eq $Own) 'It has the tracks of the session.'
    Assert ($delay -match '^\+?0$') "It has a delay of $delay ms."
  }
}

Scenario 'tracks-of-a-film' {
  if (-not $StandIn) { Skip 'the tracks of one film and of the next' $NoStandIn; return }
  $mark = [char]0x2713
  $all = { "the sound '$(Get-Tracks 'Audio')', the subtitles '$(Get-Tracks 'Subtitles')'" }
  $new = Join-Path $Media 'Never seen.mkv'
  Copy-Item (Get-FilmPath $Films[0]) $new -Force
  Step 'the next film begins with its own tracks' {
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @($new) 'Never seen'
    $own = & $all
    Write-Line "  the film by itself: $own"
    New-Profile
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @((Get-FilmPath $Films[1])) $Films[1]
    Get-Tracks 'Audio' 'fra'
    Get-Tracks 'Subtitles' 'Off'
    $first = & $all
    Write-Line "  the first film: $first"
    Save-Picture 'the first film' $MainWindow
    Assert ($first -match "$mark\s+fra" -and $first -notmatch "subtitles '[^']*$mark") 'The tracks were not chosen.'
    Open-InPlayer @($new) 'Never seen'
    $second = & $all
    Write-Line "  the second film: $second"
    Save-Picture 'the second film' $MainWindow
    Assert ($second -eq $own) 'The second film has other tracks than by itself.'
    Open-InPlayer @((Get-FilmPath $Films[1])) $Films[1]
    $again = & $all
    Write-Line "  the first film again: $again"
    Assert ($again -eq $first) 'The first film has lost its tracks.'
  }
  Step 'the next episode of a queue goes on with the tracks that were chosen' {
    New-Profile
    $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Episodes')
    foreach ($number in 1, 2) { Copy-Item (Get-FilmPath $Films[0]) (Join-Path $folder "Tidewater S01E0$number.mkv") -Force }
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @((Join-Path $folder 'Tidewater S01E01.mkv')) 'Tidewater S01E01'
    Get-Tracks 'Audio' 'fra'
    Get-Tracks 'Subtitles' 'Off'
    $first = & $all
    Write-Line "  the first episode: $first"
    Assert ($first -match "$mark\s+fra" -and $first -notmatch "subtitles '[^']*$mark") 'The tracks were not chosen.'
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Find 'Tidewater S01E02*' 'Text' $MainWindow -Seconds 15 | Out-Null
    Start-Sleep -Seconds 3
    $second = & $all
    Write-Line "  the second episode: $second"
    Save-Picture 'the second episode' $MainWindow
    Assert ($second -eq $first) 'The second episode has other tracks.'
  }
  Step 'a film with its second sound comes after a video with one' {
    New-Profile
    $file = Join-Path $Profiles 'history.json'
    $history = Get-Content $file -Raw | ConvertFrom-Json -AsHashtable
    $history[(Get-FilmPath $Films[1])].AudioId = 2
    $history | ConvertTo-Json -Depth 6 | Set-Content $file
    $clip = Join-Path $Media 'One sound.mkv'
    & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -loglevel error -y -i (Get-FilmPath $Films[0]) -map 0:v -map 0:a:0 -t 60 -c copy $clip
    Assert ($LASTEXITCODE -eq 0) 'The video was not made.'
    Start-Player
    Set-Size $MainWindow 1280 800
    Open-InPlayer @($clip) 'One sound'
    Write-Line "  the video: $(Get-Tracks 'Audio')"
    Press (Find 'Home' 'Button' $MainWindow)
    Press (Find "$($Films[1])*" 'Button' $MainWindow)
    Find "$($Films[1])*" 'Text' $MainWindow | Out-Null
    Start-Sleep -Seconds 3
    $sound = Get-Tracks 'Audio'
    Write-Line "  the film: $sound"
    Save-Picture 'the film after the video' $MainWindow
    Assert ($sound -match "$mark\s+fra" -and ([regex]::Matches($sound, $mark)).Count -eq 1) 'Its second sound does not play.'
    Close-Media
    Assert ((Read-History)[(Get-FilmPath $Films[1])].AudioId -eq 2) 'History has another sound.'
  }
}

Scenario 'jellyfin-external-subtitles' -Group 'chosen-jellyfin-tracks' {
  if (-not $StandIn) { Skip 'Jellyfin external subtitles' $NoStandIn; return }
  $server = New-JellyfinServer -Playable -Subtitles
  try {
    Step 'a private session asks only for the chosen text' {
      New-Profile
      Start-Player
      Set-Size $MainWindow 1280 800
      $window = Open-JellyfinSignedIn $server
      Find 'Harbour Bell*' 'ListItem' $window -Seconds 15 | Out-Null
      Switch-PrivateTo $true
      Open-Row 'Harbour Bell' $window
      Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
      Close-Window $window
      Wait-For 'the local listing' { (Get-Tracks 'Subtitles') -match 'Русский · Jellyfin · SDH' } 15 | Out-Null
      Assert (-not ($server.Calls.ToArray() -match '/Subtitles/')) 'A subtitle was fetched without a choice.'
      Get-Tracks 'Subtitles' 'Русский · Jellyfin · SDH'
      Wait-For 'the chosen text' { (Get-Tracks 'Subtitles') -match "$([char]0x2713)\s+Русский · Jellyfin · SDH" } 15 | Out-Null
      $reads = @($server.Calls.ToArray() -match '/Subtitles/')
      Assert ($reads.Count -eq 1 -and $reads[0] -match '/Subtitles/3/') 'The server was asked for other tracks.'
      Stop-Player
    }
    Step 'the film lists SRT, WebVTT and styled ASS without replacing a viewer choice' {
      New-Profile
      Start-Player
      Set-Size $MainWindow 1280 800
      $window = Open-JellyfinSignedIn $server
      $server.HoldFor = '/Subtitles/'
      Open-Row 'Harbour Bell' $window
      Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
      Close-Window $window
      Get-Tracks 'Subtitles' 'fra'
      $server.HoldFor = $null
      Wait-For 'the ASS request' { $server.Calls.ToArray() -match '/Subtitles/4/0/Stream.ass' } 15 | Out-Null
      Wait-For 'all three subtitle tracks' {
        $names = Get-Tracks 'Subtitles'
        $names -match 'Русский · Jellyfin · Forced' -and $names -match 'Русский · Jellyfin · SDH' -and $names -match 'German · Jellyfin'
      } 15 | Out-Null
      $mark = [char]0x2713
      Assert ((Get-Tracks 'Subtitles') -match "$mark\s+fra") 'The selected track changed.'
      Get-Tracks 'Subtitles' 'German · Jellyfin'
      Assert ((Get-Tracks 'Subtitles') -match "$mark\s+German · Jellyfin") 'The ASS track was not selected.'
    }
  } finally { $server.Dispose() }
}

# The card of a Jellyfin film of a private session loads the film once more (#1625).
Scenario 'chosen-jellyfin-tracks' {
  if (-not $StandIn) { Skip 'the tracks of a Jellyfin film chosen after a private session' $NoStandIn; return }
  $mark = [char]0x2713
  $server = New-JellyfinServer -Playable
  $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Subtitles')
  try {
    foreach ($gone in $false, $true) {
      Step "the card of a Jellyfin film of the session keeps its tracks$($gone ? ', and a file that is gone spoils no other' : ' and the file of the viewer')" {
        $names = $gone ? @('gone.srt', 'stays.srt') : @('mine.srt')
        foreach ($name in $names) { "1`n00:00:01,000 --> 00:10:00,000`nOf $name`n" | Set-Content (Join-Path $folder $name) }
        New-Profile
        Start-Player
        Set-Size $MainWindow 1280 800
        $window = Open-JellyfinSignedIn $server
        Find 'Harbour Bell*' 'ListItem' $window -Seconds 15 | Out-Null
        Switch-PrivateTo $true
        Open-Row 'Harbour Bell' $window
        Find 'Harbour Bell*' 'Text' $MainWindow -Seconds 20 | Out-Null
        Start-Sleep -Seconds 3
        Close-Window $window
        Get-Tracks 'Audio' 'fra'
        foreach ($name in $names) { Add-SubtitleFile (Join-Path $folder $name) }
        $sound = Get-Tracks 'Audio'; $texts = Get-Tracks 'Subtitles'
        Write-Line "  before: '$sound', '$texts'"
        Assert ($sound -match "$mark\s+fra" -and $texts -match "$mark\s+$($names[-1])") 'The tracks were not chosen.'
        Switch-PrivateTo $false -Playing
        if ($gone) { Remove-Item (Join-Path $folder 'gone.srt') }
        $time = Get-PlayingTime
        Press (Find 'Home' 'Button' $MainWindow)
        Press (Find 'Harbour Bell*' 'Button' $MainWindow -Seconds 15)
        Start-Sleep -Seconds 5
        $soundNow = Get-Tracks 'Audio'; $textsNow = Get-Tracks 'Subtitles'
        Write-Line "  after:  '$soundNow', '$textsNow'; it was at $time s and is at $(Get-PlayingTime) s"
        Save-Picture "after the card$($gone ? ', a file is gone' : '')" $MainWindow
        Assert ($soundNow -eq $sound) 'The sound is another one.'
        if ($gone) { Assert ($textsNow -match "$mark\s+stays.srt" -and $textsNow -notmatch 'gone.srt') 'The file that is there does not play.' }
        else { Assert ($textsNow -eq $texts) 'The subtitles are others.' }
      }
    }
  } finally { $server.Dispose() }
}

# The queue of a video that waited, played in a private session and changed after it (#1625, #1641).
Scenario 'waiting-queue-kept' {
  if (-not $StandIn) { Skip 'the queue of a video that waited, after a private session' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    foreach ($session in $false, $true) {
    Step "what was added$($session ? ' after a private session' : ''), and Repeat, stay when the video is chosen on Home" {
      Start-InWaitingVideo $server
      if ($session) { Switch-PrivateTo $true }
      Start-Waiting
      if ($session) { Switch-Private -Playing }
      Start-Sleep -Seconds 2
      $toHome = { [Desk]::SetForegroundWindow($MainWindow) | Out-Null; Get-PlayingTime | Out-Null; Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700 }
      & $toHome
      (Find "$($Films[1])*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
      Press (Find 'Play Next' 'MenuItem')
      $said = Find "$([char]0x201C)$($Films[1])$([char]0x201D) plays next*" 'Text' $MainWindow
      Write-Line "  '$($said.Current.Name)'"
      Press (Find 'Return to video*' 'Button' $MainWindow); Start-Sleep -Seconds 1
      Assert (Open-UpNext) 'Up Next has not opened.'
      $script:off = Get-Mark 'RepeatButton'
      Press (Find-Id 'RepeatButton' $MainWindow); Start-Sleep -Milliseconds 700
      [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
      $before = (Get-UpNext) -join ' / '; $script:on = Get-Mark 'RepeatButton'
      Save-Picture 'Up Next before' $MainWindow
      Write-Line "  before: $before"
      Assert ($before -match [regex]::Escape($Films[1])) 'The film was not added.'
      Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700
      & $toHome
      $card = Wait-For 'its card' { Find-All '*uicheck0001*' 'Button' $MainWindow | Where-Object { $_.Current.Name -notlike 'More*' } | Select-Object -First 1 } 10
      Write-Line "  the card: '$($card.Current.Name)'"
      Press $card
      Start-Sleep -Seconds 5
      Assert (Open-UpNext) 'Up Next has not opened after the choice.'
      [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
      $after = (Get-UpNext) -join ' / '; $now = Get-Mark 'RepeatButton'
      Save-Picture 'Up Next after' $MainWindow
      Write-Line "  after:  $after"
      Assert ($after -eq $before) 'The queue has changed.'
      Stop-Player
      Write-Line "  its button differs from off by $(Get-Difference $off $now), from before by $(Get-Difference $on $now)"
      Assert ((Get-Difference $on $now) -eq 0 -and (Get-Difference $off $now) -gt 0) 'Repeat has changed.'
    }
    }
    # The video of the last start plays in a session that ends, one more film is added after it and plays.
    $goesOn = {
      Start-InWaitingVideo $server
      Switch-PrivateTo $true
      Start-Waiting
      Switch-PrivateTo $false -Playing
      Get-PlayingTime | Out-Null
      Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700
      (Find "$($Films[1])*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
      Press (Find 'Play Next' 'MenuItem')
      Find "$([char]0x201C)$($Films[1])$([char]0x201D) plays next*" 'Text' $MainWindow | Out-Null
      # By the bar, which only shows the video again. Its card is a choice: the queue is an ordinary one after it, and does not
      # wait once it is closed, as without a session (#1675). See 'queue-after-choice'.
      Press (Find 'Return to video' 'Button' $MainWindow); Start-Sleep -Seconds 1
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find "$($Films[1])*" 'Text' $MainWindow -Seconds 15 | Out-Null
      Start-Sleep -Seconds 2
    }
    $document = { Get-ChildItem $Profiles -Filter 'queue-resume*.json' | Select-Object -First 1 | Get-Content -Raw | ConvertFrom-Json }
    Step 'a film that was added after a private session and goes to the Trash while it plays costs no queue' {
      & $goesOn
      Copy-Item (Get-FilmPath $Films[1]) (Join-Path $env:RUNNER_TEMP 'kept.mkv') -Force
      try {
        Get-PlayingTime | Out-Null # the controls come
        Press (Find 'Home' 'Button' $MainWindow)
        Press (Find 'History' 'Button' $MainWindow)
        Press (Find "More, $($Films[1])" 'Button' $MainWindow)
        Press (Find 'Move to Trash…' 'MenuItem')
        Press (Find 'Move to Trash' 'Button' $MainWindow)
        Find 'Moved to Trash*' 'Text' $MainWindow | Out-Null
        Press (Find 'Home' 'Button' $MainWindow)
        foreach ($start in 'now', 'the next start') {
          if ($start -ne 'now') { Stop-Player; Start-Player; Set-Size $MainWindow 1280 800 }
          $now = Get-Waiting
          Save-Picture "after the Trash, $start" $MainWindow
          Write-Line "  ${start}: $($now.All)"
          Assert ($now.Rows -eq 'The page of uicheck0001 / YouTube video') 'The queue is another one.'
        }
      } finally { Copy-Item (Join-Path $env:RUNNER_TEMP 'kept.mkv') (Get-FilmPath $Films[1]) -Force }
    }
    Step 'a queue that is shuffled after a private session begins with the video that waits' {
      foreach ($turn in 1..2) { # the order is a matter of chance
        & $goesOn
        Assert (Open-UpNext) 'Up Next has not opened.'
        Press (Find-Id 'ShuffleButton' $MainWindow); Start-Sleep -Milliseconds 700
        Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700
        Close-Media
        Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
        Stop-Player
        $kept = & $document
        Write-Line "  it waits at $($kept.index) of $(@($kept.paths).Count), and plays in the order $($kept.playback.order -join ', ')"
        Assert (@($kept.playback.order).Count -eq 3) 'It is not shuffled.'
        Assert ($kept.playback.order[0] -eq $kept.index) 'It does not begin with what waits.'
      }
    }
    # Of what is changed in and after the session, the second stays with the queue that comes back (#1654).
    foreach ($way in 'the video is closed', 'a song is opened', 'the player quits') {
      Step "what was added after a private session, and Repeat, stay when $way, and what was added in it goes" {
        Start-InWaitingVideo $server
        Switch-PrivateTo $true
        Start-Waiting
        $add = { param([string]$Name)
          [Desk]::SetForegroundWindow($MainWindow) | Out-Null; Get-PlayingTime | Out-Null
          Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700
          (Find "$Name*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
          Press (Find 'Play Next' 'MenuItem')
          Find "$([char]0x201C)$Name$([char]0x201D) plays next*" 'Text' $MainWindow | Out-Null
          Press (Find 'Return to video*' 'Button' $MainWindow); Start-Sleep -Seconds 1
        }
        & $add $Films[2]
        Switch-PrivateTo $false -Playing
        & $add $Films[1]
        Assert (Open-UpNext) 'Up Next has not opened.'
        $off = Get-Mark 'RepeatButton'
        Press (Find-Id 'RepeatButton' $MainWindow); Start-Sleep -Milliseconds 700
        [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
        $on = Get-Mark 'RepeatButton'
        Write-Line "  before: $((Get-UpNext) -join ' / ')"
        Assert ((Get-Difference $off $on) -gt 0) 'Repeat is not on.'
        Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700
        if ($way -like '*closed') {
          Close-Media
        } elseif ($way -like '*song*') {
          Press (Find 'Home' 'Button' $MainWindow)
          $music = Open-Other 'Music'
          Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
          (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
          Press (Find 'Play First Light' 'Button' $music)
          Start-Sleep -Seconds 3
          Close-Window $music
          [Desk]::SetForegroundWindow($MainWindow) | Out-Null
          if (-not (Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'ParkedButton' })) {
            [Desk]::Move(600, 400); Start-Sleep -Milliseconds 300
            Press (Find 'Home' 'Button' $MainWindow)
          }
          Press (Find-Id 'ParkedButton' $MainWindow)
        }
        foreach ($start in ($way -like '*quits' ? @('the next start') : @('now', 'the next start'))) {
          if ($start -ne 'now') { Stop-Player; Start-Player; Set-Size $MainWindow 1280 800 }
          Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
          Press (Find-Id 'WaitingUpNextButton' $MainWindow); Start-Sleep -Milliseconds 700
          [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
          $rows = (Get-UpNext) -join ' / '; $mark = Get-Mark 'RepeatButton'
          Save-Picture "$way, $start" $MainWindow
          Write-Line "  ${start}: $rows; its button differs from on by $(Get-Difference $on $mark)"
          Assert ($rows -match [regex]::Escape($Films[1])) 'What was added after the session is gone.'
          Assert ($rows -notmatch [regex]::Escape($Films[2])) 'What was added in the session is there.'
          Assert ($rows -match 'YouTube video') 'The entry from before the session is gone.'
          Assert ((Get-Difference $on $mark) -eq 0) 'Repeat is off.'
          Press (Find-Id 'WaitingUpNextButton' $MainWindow); Start-Sleep -Milliseconds 500
        }
      }
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

# The session reopened the waiting video in a different queue (#1675).
Scenario 'reopened-queue-edits' -Group 'waiting-queue-kept' {
  if (-not $StandIn) { Skip 'changes beside a waiting video' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    foreach ($song in $false, $true) {
      Step "Play Next after a private session survives restart with $($song ? 'a song' : 'the neighbouring film') playing" {
        Start-InWaitingVideo $server
        Switch-PrivateTo $true
        $list = Join-Path $Media 'reopened.m3u'
        '#EXTM3U', (Get-FilmPath $Films[2]), 'https://www.youtube.com/watch?v=uicheck0001' | Set-Content $list
        Open-InPlayer @($list) $Films[2]
        if ($song) {
          Press (Find 'Home' 'Button' $MainWindow)
          $music = Open-Other 'Music'
          Find 'Evening Tide' 'Text' $music -Seconds 30 | Out-Null
          (Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
          Press (Find 'Play First Light' 'Button' $music)
          Start-Sleep -Seconds 3
          Close-Window $music
        }
        Switch-PrivateTo $false -Playing
        Get-PlayingTime | Out-Null
        Press (Find 'Home' 'Button' $MainWindow)
        (Find "$($Films[1])*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
        Press (Find 'Play Next' 'MenuItem')
        Find "$([char]0x201C)$($Films[1])$([char]0x201D) plays next*" 'Text' $MainWindow | Out-Null
        Stop-Player
        Start-Player
        Set-Size $MainWindow 1280 800
        $rows = (Get-Waiting).Rows
        Assert ($rows -eq "The page of uicheck0001 / $($Films[1]) / YouTube video") "Unexpected queue after restart: $rows"
      }
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

Scenario 'media-panel-youtube' {
  if (-not $StandIn) { Skip 'the media panel of Windows and YouTube' $NoStandIn; return }
  Start-PanelReader
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    Step 'the videos of a playlist of the session have no name in the panel, also after it' {
      Start-WithOneFilm
      Set-YouTubeAnswers $server
      $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
      Save-YtDlp $server.Port 300
      $list = Join-Path $Media 'videos.m3u'
      '#EXTM3U', 'https://www.youtube.com/watch?v=uicheck0002', 'https://www.youtube.com/watch?v=uicheck0003' | Set-Content $list
      Switch-PrivateTo $true
      Open-InPlayer @($list) 'The page of uicheck0002'
      Assert-Unnamed 'in the session' 3
      Switch-PrivateTo $false -Playing
      Assert-Unnamed 'the session is over'
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null
      Send-Key 'PageDown'
      Find 'The page of uicheck0003' 'Text' $MainWindow -Seconds 20 | Out-Null
      Assert-Unnamed 'after Next, after the session' 5
      Open-InPlayer @('https://www.youtube.com/watch?v=uicheck0003') 'The page of uicheck0003'
      Assert-Named 'The page of uicheck0003' 'opened again'
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; if (-not $Panel.HasExited) { $Panel.Kill() } }
}

# A fast-start file has the index up front. The server never sends the part we jump to (#1826).
Scenario 'unanswered-seek' -Group 'clear-while-loading' {
  if (-not $StandIn) { Skip 'unanswered seek' $NoStandIn; return }
  $server = [FakeServer]::new()
  try {
    Step 'after three seconds the queue and History keep the last picture played' {
      New-Profile
      $film = Join-Path $Media 'seek.mp4'
      & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -loglevel error -y -i (Get-FilmPath $Films[0]) -map 0:v -map 0:a:0 -c copy -movflags +faststart $film
      if ($LASTEXITCODE) { throw 'Could not prepare the seek fixture.' }
      $bytes = [IO.File]::ReadAllBytes($film)
      $server.Bytes('^GET /seek.mp4', 'video/mp4', $bytes)
      $server.HoldAfterBytes = [int]($bytes.Length / 4)
      $address = "http://127.0.0.1:$($server.Port)/seek.mp4"
      $list = Join-Path $Media 'seek.m3u'
      '#EXTM3U', $address, (Get-FilmPath $Films[1]) | Set-Content $list
      Start-Player @($list)
      Wait-For 'playback before the seek' { (Get-PlayingTime) -gt 3 } 20 | Out-Null
      Send-Key 'J'
      Find 'Go to time' 'Text' $MainWindow | Out-Null
      Send-Text '480'
      Press (Find 'Go' 'Button' $MainWindow)
      Wait-For 'the pending seek' { $server.WaitingForBytes -and (Get-PlayingTime) -ge 470 } 10 | Out-Null
      Start-Sleep -Seconds 4
      Stop-Player
      $queue = Get-ChildItem $Profiles -Filter 'queue-resume*.json' | Select-Object -First 1 | Get-Content -Raw | ConvertFrom-Json
      foreach ($place in @($queue.position, (Get-Place $address))) {
        Assert ($place -gt 0 -and $place -lt 150) "Saved $place seconds after an unanswered seek."
      }
    }
  } finally { $server.Dispose() }
}

# The film comes from a server on this computer that answers when it is told to, so it loads for as long as it takes to
# clear History.
Scenario 'clear-while-loading' {
  if (-not $StandIn) { Skip 'History is cleared while a film loads' $NoStandIn; return }
  $server = [FakeServer]::new()
  $server.Bytes('^GET /film.mkv', 'video/x-matroska', [IO.File]::ReadAllBytes((Get-FilmPath $Films[0])))
  $address = "http://127.0.0.1:$($server.Port)/film.mkv"
  try {
    foreach ($clear in $false, $true) {
      Step ($clear ? 'History is cleared while a film loads: it plays from its beginning' : 'a film that loads slowly goes to its place in History') {
        New-Profile
        $history = Read-History
        $history[$address] = @{ Position = 300; Duration = 600; Finished = $false; LastOpenedUtc = [DateTime]::UtcNow.ToString('o'); Title = 'Slow Ferry'; Bookmarks = @(); UserChapters = @() }
        $history | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'history.json')
        Start-Player
        $settings = Open-YouTubeSettings
        $button = Find 'Clear watch history…' 'Button' $settings
        Show-Element $button
        $server.Hold = $true
        $asked = $server.Calls.Count
        Press (Find 'Resume, Slow Ferry' 'Button' $MainWindow)
        Wait-For 'the player to ask for the film' { $server.Calls.Count -gt $asked } 10 | Out-Null
        if ($clear) {
          [Desk]::SetForegroundWindow($settings) | Out-Null
          Press $button
          Press (Find 'Clear' 'Button' $settings)
          Find 'Cleared * items' 'Text' $settings | Out-Null
          Save-Picture 'History is cleared while the film loads' -Screen
        }
        $server.Hold = $false
        Close-Window $settings
        Start-Sleep -Seconds 5
        $time = Get-PlayingTime
        Write-Line "  it plays at $time s"
        Save-Picture ($clear ? 'the film after History was cleared' : 'the film at its place') $MainWindow
        if ($clear) { Assert ($time -gt 0 -and $time -lt 60) "It plays at $time s." }
        else { Assert ($time -ge 300 -and $time -lt 360) "It plays at $time s." }
      }
      $server.Hold = $false
      Stop-Player
    }
  } finally { $server.Dispose() }
}

# The player closed thirty times by its own X, as a viewer does. After each the exit code is 0, everything was saved
# before the process ended, and nothing of the player runs on. With a film where the engine is there.
function Test-Closings([string]$What, [scriptblock]$Before, [scriptblock]$After) {
  New-Profile
  $script:Closed = 0
  $film = Get-FilmPath $Films[0]
  foreach ($ten in 1..3) {
    Step "$What, closings $($ten * 10 - 9) to $($ten * 10)" {
      foreach ($turn in 1..10) {
        $which = "Closing $($ten * 10 - 10 + $turn)"
        if ($Player -and -not $Player.HasExited) { Stop-Player } # left by a step that failed
        Save-Logs # so that the log is of this start alone
        Start-Player @($film)
        if ($ten -eq 1 -and $turn -eq 1) { Write-Line "  the engine: $(Get-Engine)" }
        & $Before
        if ($turn -eq 1) { Save-Picture "$What, before" -Screen }
        $frame = [Desk]::FrameOf($MainWindow)
        [Desk]::SetForegroundWindow($MainWindow) | Out-Null
        [Desk]::Move($frame.Right - 22, $frame.Top + 200); Start-Sleep -Milliseconds 80 # the X shows when the mouse moves
        [Desk]::Move($frame.Right - 22, $frame.Top + 16); Start-Sleep -Milliseconds 80
        [Desk]::Mouse(0x2); [Desk]::Mouse(0x4)
        Assert $Player.WaitForExit(12000) "$which`: the player did not end within 12 s."
        Save-Crash | Out-Null
        Assert ($Player.ExitCode -eq 0) ('{0}: it ended with 0x{1:X8}.' -f $which, $Player.ExitCode)
        $lines = @((Read-Logs) -split "`n" | Where-Object { $_ -match '\[(STEP|WARN|FATAL)' })
        $saved = @($lines | Where-Object { $_ -match 'player shutdown: done' }).Count
        Assert ($saved -eq 1) "$which`: the log says $saved times that the player has shut down."
        Assert ($lines[-1] -match 'the last window has closed; this process exits') "$which`: the log ends with '$($lines[-1])'."
        Assert (-not (Get-Process OkPlayer -ErrorAction Ignore)) "$which`: a process of the player runs on."
        $script:Closed++
        & $After
      }
    }
  }
  Write-Line "  good closings: $Closed of 30"
}

# The window and the media panel of Windows ask for the cover of a song at the same moment, and the first song after a start
# was left with an empty place now and then (#1689).
Scenario 'first-cover' {
  if (-not $StandIn) { Skip 'the cover of the first song after a start' $NoStandIn; return }
  $song = Join-Path (New-Item -ItemType Directory -Force (Join-Path $Media 'One song')) 'Many Colours.mp3'
  # A picture with a pattern, always the same: one of a single colour is written too quickly to be met half done.
  & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -loglevel error -y -f lavfi -i 'sine=440' -f lavfi `
    -i 'gradients=size=640x360:c0=0x204080:c1=0xE09050:x0=0:y0=0:x1=640:y1=360:duration=1:rate=1:seed=1,hue=h=108' `
    -map '0:a' -map '1:v' -t 60 '-c:a' libmp3lame '-c:v' mjpeg '-frames:v' 1 '-disposition:v' attached_pic -id3v2_version 3 -metadata 'title=Many Colours' $song
  if ($LASTEXITCODE) { throw 'The song was not made.' }
  Step 'the first song after a start has its cover, 10 times' {
    $seen = foreach ($turn in 1..10) {
      Stop-Player # it looks at the song once more as it closes
      (Get-Item $song).LastWriteTimeUtc = [DateTime]::UtcNow.AddMinutes(-$turn) # another file for the player, whose cover it has not got yet
      Start-WithOneFilm
      Open-InPlayer @($song) 'Many Colours'
      $frame = [Desk]::FrameOf($MainWindow)
      $look = Get-Look ([System.Windows.Rect]::new(($frame.Left + $frame.Right) / 2 - 90, $frame.Top + 235, 180, 180))
      $what = $look.Coloured -gt 10000 ? 'the cover' : -not $look.Coloured -and $look.Contrast -lt 12 ? 'nothing' : 'the note'
      Write-Line "  start ${turn}: $what ($($look.Coloured) coloured, contrast $($look.Contrast))"
      if ($what -ne 'the cover' -or $turn -eq 1) { Save-Picture "start $turn, $what" $MainWindow }
      $what
    }
    $bad = @($seen | Where-Object { $_ -ne 'the cover' })
    Assert (-not $bad) "Not the cover $($bad.Count) times of 10: $($bad -join ', ')."
  }
}

# The pictures of History and Home as the player makes them itself: of ordinary films, of files that cannot be played, and of
# very short ones. A bad file gets none, and holds up none of the others.
Scenario 'made-pictures' {
  $folder = New-Item -ItemType Directory -Force (Join-Path $Media 'Pictures to make')
  $ffmpeg = Join-Path (Split-Path $App) 'ffmpeg.exe'
  $make = { param([string]$Name, [string]$Length, [string[]]$More)
    & $ffmpeg -hide_banner -loglevel error -y -f lavfi -i 'testsrc2=size=1280x720:rate=25' -t $Length '-c:v' libx264 -preset ultrafast -pix_fmt yuv420p @More (Join-Path $folder $Name)
    if ($LASTEXITCODE) { throw "$Name was not made." } }
  & $make 'Plain one.mkv' 60; & $make 'Plain two.mp4' 60; & $make 'Plain three.mkv' 60
  & $make 'Half a second.mkv' 0.5; & $make 'One frame.mp4' 0.04; & $make 'Two seconds.mkv' 2
  $random = [byte[]]::new(300000); [Random]::new(7).NextBytes($random)
  [IO.File]::WriteAllBytes((Join-Path $folder 'Broken noise.mkv'), $random)
  [IO.File]::WriteAllBytes((Join-Path $folder 'Broken empty.mkv'), [byte[]]::new(0))
  $whole = [IO.File]::ReadAllBytes((Join-Path $folder 'Plain two.mp4')) # its index is at the end
  $half = [byte[]]::new([int]($whole.Length / 2)); [Array]::Copy($whole, $half, $half.Length)
  [IO.File]::WriteAllBytes((Join-Path $folder 'Broken cut.mp4'), $half)
  $good = 'Plain one.mkv', 'Half a second.mkv', 'Plain two.mp4', 'One frame.mp4', 'Two seconds.mkv', 'Plain three.mkv'
  $bad = 'Broken noise.mkv', 'Broken empty.mkv', 'Broken cut.mp4'
  $order = 'Broken noise.mkv', 'Plain one.mkv', 'Broken empty.mkv', 'Half a second.mkv', 'Broken cut.mp4', 'Plain two.mp4', 'One frame.mp4', 'Two seconds.mkv', 'Plain three.mkv'
  $begin = { param([bool]$Known) # whether the length is in History, as for a film that has played
    New-Profile -NoHistory
    $history = [ordered]@{}; $n = 0
    foreach ($name in $order) {
      $n++
      $history[(Join-Path $folder $name)] = [ordered]@{ Position = 0; Duration = ($Known ? ($name -match 'Half' ? 0.5 : $name -match 'One frame' ? 0.04 : $name -match 'Two sec' ? 2 : 60) : 0)
        Finished = $false; LastOpenedUtc = [DateTime]::UtcNow.AddMinutes(-$n).ToString('o'); Title = [IO.Path]::GetFileNameWithoutExtension($name); Bookmarks = @(); UserChapters = @() }
    }
    $history | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'history.json')
  }
  $lookFor = { param([Diagnostics.Stopwatch]$Clock, [string[]]$Wanted) # when each has its picture
    $when = [ordered]@{}
    while ($Clock.Elapsed.TotalSeconds -lt 75 -and $when.Count -lt $Wanted.Count) {
      try { $now = Read-History } catch { $now = $null } # it is being written
      if ($now) {
        foreach ($name in $Wanted) {
          $entry = $now[(Join-Path $folder $name)]
          if (-not $when.Contains($name) -and $entry -and $entry['PosterPath'] -and (Test-Path $entry['PosterPath'])) { $when[$name] = $Clock.Elapsed.TotalSeconds }
        }
      }
      Start-Sleep -Milliseconds 200
    }
    Write-Line "  pictures: $(@($when.Keys | ForEach-Object { '{0} {1:n1} s' -f $_, $when[$_] }) -join ', ')"
    $when
  }
  foreach ($known in $true, $false) {
    $which = $known ? 'the length is known' : 'the length is not known'
    Step "every good film has its picture on History, $which" {
      & $begin $known
      Start-Player
      Set-Size $MainWindow 1440 900
      $clock = [Diagnostics.Stopwatch]::StartNew()
      Press (Find 'History' 'Button' $MainWindow)
      $when = & $lookFor $clock $good
      Start-Sleep -Seconds 2
      Press (Find 'Show as list' 'Button' $MainWindow); Start-Sleep -Milliseconds 700
      Save-Picture "History as a list, $which" $MainWindow
      Press (Find 'Show as grid' 'Button' $MainWindow); Start-Sleep -Milliseconds 700
      Save-Picture "History as a grid, $which" $MainWindow
      $late = @($good | Where-Object { -not $when.Contains($_) })
      Assert (-not $late) "No picture within 75 s: $($late -join ', ')."
    }
    Step "a file that cannot be played has none, $which" {
      $now = Read-History
      foreach ($name in $bad) {
        $poster = $now[(Join-Path $folder $name)]['PosterPath']
        Write-Line "  ${name}: '$($poster ? (Split-Path $poster -Leaf) : '')'"
        Assert (-not $poster -or -not (Test-Path $poster)) "$name has a picture."
      }
    }
    Step "Home shows them, also after the next start, $which" {
      Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Seconds 1
      Save-Picture "Home, $which" $MainWindow
      Stop-Player
      Start-Player
      Set-Size $MainWindow 1440 900
      Start-Sleep -Seconds 2
      Save-Picture "Home after the next start, $which" $MainWindow
    }
    Step "every good film on Home has its picture when Home is seen first, $which" {
      & $begin $known
      Start-Player
      $first = $order[0..4] | Where-Object { $_ -in $good } # the large card and the four after it
      $when = & $lookFor ([Diagnostics.Stopwatch]::StartNew()) $first
      Set-Size $MainWindow 1440 900
      Start-Sleep -Seconds 1
      Save-Picture "Home seen first, $which" $MainWindow
      $late = @($first | Where-Object { -not $when.Contains($_) })
      Assert (-not $late) "No picture within 75 s: $($late -join ', ')."
    }
  }
}

# The pictures are of one colour, so whatever is drawn over them is seen.
Scenario 'unknown-length' {
  New-Profile -NoHistory
  $plain = Join-Path (New-Item -ItemType Directory -Force (Join-Path $Profiles 'posters')) 'ui-check-plain.png'
  & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -loglevel error -y -f lavfi -i 'color=c=0x4080C0:size=640x360' '-frames:v' 1 $plain
  if ($LASTEXITCODE) { throw 'The picture was not made.' }
  $history = [ordered]@{}; $n = 0
  foreach ($film in @('The large card', 600, $false), @('Known length', 600, $false), @('No length', 0, $false), @('Negative length', -1, $false), @('Finished one', 600, $true)) {
    $history[(Get-FilmPath $Films[$n])] = [ordered]@{ Position = ($film[2] ? 0 : 300); Duration = $film[1]; Finished = $film[2]
      LastOpenedUtc = [DateTime]::UtcNow.AddMinutes(-1 - $n).ToString('o'); Title = $film[0]; PosterPath = $plain; Bookmarks = @(); UserChapters = @() }
    $n++
  }
  $history | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $Profiles 'history.json')
  Start-Player
  Set-Size $MainWindow 1440 900
  Step 'a card of Home has the dark badge only when there is something to say in it' {
    Find 'Known length, 5m left' 'Button' $MainWindow | Out-Null
    Save-Picture 'Home' $MainWindow
    $wrong = foreach ($card in @('Known length, 5m left', $true), @('No length', $false), @('Negative length', $false), @('Finished one, Finished', $true)) {
      $box = (Find $card[0] 'Button' $MainWindow).Current.BoundingRectangle
      # The badge ends 7 from the right and 9 above the lower edge of the picture, which is 110 high.
      $look = Get-Look ([System.Windows.Rect]::new($box.Right - 24, $box.Top + 82, 20, 20))
      Write-Line "  $($card[0]): contrast $($look.Contrast)"
      if (($look.Contrast -gt 25) -ne $card[1]) { "'$($card[0])' has $($card[1] ? 'no badge' : 'a badge')" }
    }
    Assert (-not $wrong) "$($wrong -join ', ')."
  }
  Step 'so does a card of History' {
    Press (Find 'History' 'Button' $MainWindow)
    Press (Find 'Show as grid' 'Button' $MainWindow)
    Find 'No length' 'Text' $MainWindow | Out-Null
    Save-Picture 'History as a grid' $MainWindow
    foreach ($text in '5m left', 'Finished') { Assert (Test-Shown $text 'Text' $MainWindow) "'$text' is not there." }
    $said = @(Find-All '*m in *' 'Text' $MainWindow | ForEach-Object { $_.Current.Name })
    Assert (-not $said) "Without a length it says '$($said -join "', '")'."
  }
}

Scenario 'closing' { Test-Closings 'a plain close' { } { } }

# The browser of the sign-in window holds its profile a moment longer than the window lives. The page of Google is not
# opened: its address leads to this machine, where nothing answers.
Scenario 'closing-sign-in' {
  if ($env:CI -ne 'true') { Skip 'closing with the sign-in window open' 'It changes the hosts file, so it runs in CI only.'; return }
  $hosts = Join-Path $env:SystemRoot 'System32\drivers\etc\hosts'
  $was = [IO.File]::ReadAllText($hosts)
  $script:Kept = 0
  try {
    [IO.File]::WriteAllText($hosts, "$was`r`n127.0.0.1 accounts.google.com`r`n127.0.0.1 www.youtube.com`r`n")
    Test-Closings 'a close with the sign-in window open' {
      [Desk]::SetForegroundWindow($MainWindow) | Out-Null # by the keys: over a film there is no button of Settings
      [Desk]::Key(0x11, $false, $false); [Desk]::Key(0xBC, $false, $false); [Desk]::Key(0xBC, $true, $false); [Desk]::Key(0x11, $true, $false)
      $settings = Wait-Window 'Settings*'
      Select-Page 'Integration' $settings
      $button = Find-Id 'YouTubeSignInButton' $settings
      Show-Element $button
      Press $button
      $window = Wait-Window 'Sign in to YouTube'
      Wait-For 'its browser' { -not (Test-Shown 'Opening the sign-in…' 'Text' $window) -and (Get-ProfileCount) -eq 1 } 30 | Out-Null
      Assert (-not (Test-Shown 'The sign-in window could not open' 'Text' $window)) 'The sign-in window did not open.'
      Start-Sleep -Milliseconds 800
    } {
      if (Get-ProfileCount) {
        $script:Kept++
        Start-Sleep -Seconds 2 # a start tries once, and the browser may still hold it
        Start-Player
        Wait-For 'the next start to remove the profile' { (Get-ProfileCount) -eq 0 } 10 | Out-Null
        Stop-Player
      }
    }
    Step 'a profile that is still held at the start goes soon after it is let go' {
      New-Profile
      $file = Join-Path (New-Item -ItemType Directory -Force (Join-Path $Accounts 'left\EBWebView')) 'Cookies'
      $held = [IO.File]::Open($file, 'Create', 'ReadWrite', 'None') # as the browser of the player before does
      try {
        Start-Player
        Start-Sleep -Seconds 3
        Assert (Test-Path $file) 'The held file is gone already.'
      } finally { $held.Dispose() }
      Wait-For 'the player to remove it' { (Get-ProfileCount) -eq 0 } 5 | Out-Null
    }
    # Without the wait at the exit it stayed every time; with it, 3 times of 45.
    Step 'the profile is seldom left for the next start' {
      Write-Line "  left after $Kept of $Closed closings"
      Assert ($Closed -ge 10) 'Too few closings to say.'
      Assert ($Kept * 3 -le $Closed) "It was left after $Kept of $Closed closings."
    }
  } finally { [IO.File]::WriteAllText($hosts, $was) }
}

# --- Repeat and Shuffle: what the buttons show, and what plays ---------------------------------------------------
$Walk = Join-Path $Media 'Eight episodes'
function Save-Modes { # how both buttons look, on and off, with the queue open
  $look = { param($Id) [Desk]::Move(200, 200); Start-Sleep -Milliseconds 500; Get-Mark $Id }
  $script:Marks = @{ Repeat = @(& $look 'RepeatButton'); Shuffle = @(& $look 'ShuffleButton') }
  foreach ($turn in 1..2) { Press (Find-Id 'RepeatButton' $MainWindow); $Marks.Repeat += & $look 'RepeatButton' }
  Press (Find-Id 'RepeatButton' $MainWindow)
  Press (Find-Id 'ShuffleButton' $MainWindow); $Marks.Shuffle += & $look 'ShuffleButton'
  Press (Find-Id 'ShuffleButton' $MainWindow)
  Assert ((Get-Difference $Marks.Repeat[0] $Marks.Repeat[1]) -gt 0 -and (Get-Difference $Marks.Repeat[1] $Marks.Repeat[2]) -gt 0 -and
    (Get-Difference $Marks.Shuffle[0] $Marks.Shuffle[1]) -gt 0) 'The buttons look the same, on and off.'
}
function Get-Modes { # 'Repeat off, Shuffle on', from the picture of the buttons
  if (-not (Test-Modes)) { Open-UpNext | Out-Null } # a queue of one has no list
  [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
  $at = { param($Id, $Looks) $mark = Get-Mark $Id; (0..($Looks.Count - 1) | Sort-Object { Get-Difference $Looks[$_] $mark })[0] }
  "Repeat $(('off', 'all', 'one')[(& $at 'RepeatButton' $Marks.Repeat)]), Shuffle $(('off', 'on')[(& $at 'ShuffleButton' $Marks.Shuffle)])"
}
function Set-Modes([string]$Wanted) {
  foreach ($turn in 1..4) {
    $now = Get-Modes
    if ($now -eq $Wanted) { return }
    Press (Find-Id (($now -split ',')[0] -ne ($Wanted -split ',')[0] ? 'RepeatButton' : 'ShuffleButton') $MainWindow)
    Start-Sleep -Milliseconds 500
  }
  throw "The buttons do not come to '$Wanted'."
}
function Test-Modes { [bool](Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'RepeatButton' }) }
function Hide-UpNext { if (Test-Modes) { Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 700 } }
function Get-Playing([string]$Titles) { # the title over the video, which comes with the controls
  Get-PlayingTime | Out-Null
  $names = @(Find-All $Titles 'Text' $MainWindow | ForEach-Object { $_.Current.Name } | Sort-Object -Unique)
  Assert ($names.Count -eq 1) "What plays is not clear: '$($names -join ', ')'."
  $names[0]
}
# Goes through the queue by Page Down, and says what the player does: 'in order' or 'mixed', and whether it begins anew.
function Read-Behaviour([string]$Titles, [int]$Count) {
  Hide-UpNext
  $seen = @(Get-Playing $Titles); $again = $false
  foreach ($turn in 1..$Count) {
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'PageDown'
    Start-Sleep -Milliseconds 2200
    $now = Get-Playing $Titles
    if ($now -eq $seen[-1]) { break }
    if ($now -in $seen) { $again = $true; break }
    $seen += $now
  }
  Write-Line "  it plays: $($seen -join ' / ')$($again ? ", then $now again" : '')"
  $sorted = ($seen -join '|') -eq (($seen | Sort-Object) -join '|')
  [pscustomobject]@{ Order = ($sorted ? 'in order' : 'mixed'); Again = $again; Seen = $seen }
}
function Assert-Plays([string]$Modes, $Did, [int]$Count) {
  Assert ($Did.Again -eq ($Modes -match 'Repeat all')) "The button says '$Modes', and the queue $($Did.Again ? 'begins anew' : 'ends')."
  if ($Count -gt 4) { Assert (($Did.Order -eq 'mixed') -eq ($Modes -match 'Shuffle on')) "The button says '$Modes', and it plays $($Did.Order)." }
}
function Start-Walk { # the first of eight files of one folder, played and closed once, so that it leads Home
  if (-not (Test-Path $Walk)) {
    New-Item -ItemType Directory -Force $Walk | Out-Null
    foreach ($n in 1..8) { New-Item -ItemType HardLink (Join-Path $Walk "Lighthouse S01E0$n.mkv") -Target (Get-FilmPath $Films[0]) | Out-Null }
  }
  New-Profile
  Start-Player
  Set-Size $MainWindow 1280 800
  Open-InPlayer @((Join-Path $Walk 'Lighthouse S01E01.mkv')) 'Lighthouse S01E01'
  Step-Forward 2
  Assert (Open-UpNext) 'Up Next has not opened.'
  Save-Modes
}
function Choose-Card([string]$Name) { # the large card or a small one, whatever its button says
  Hide-UpNext
  Open-HomePage
  $card = Wait-For "the card '$Name'" { Find-All "*$Name*" 'Button' $MainWindow | Where-Object { $_.Current.Name -notlike 'More*' -and $_.Current.AutomationId -ne 'ParkedButton' } | Select-Object -First 1 } 10
  Write-Line "  the card: '$($card.Current.Name)'"
  Press $card
  Start-Sleep -Seconds 4
}

Scenario 'modes-ordinary' {
  if (-not $StandIn) { Skip 'Repeat and Shuffle after a click on Home' $NoStandIn; return }
  foreach ($modes in 'Repeat off, Shuffle off', 'Repeat all, Shuffle off', 'Repeat one, Shuffle on', 'Repeat all, Shuffle on') {
    foreach ($over in $false, $true) {
      Step "${modes}: a click on the card of the film$($over ? ' that a song has parked' : '') changes neither them nor Up Next" {
        Start-Walk
        Open-HomePage
        (Find "$($Films[1])*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
        Press (Find 'Play Next' 'MenuItem')
        Press (Find 'Return to video*' 'Button' $MainWindow); Start-Sleep -Seconds 1
        Set-Modes $modes
        $rows = (Get-UpNext) -join ' / '
        Save-Picture "$modes, before$($over ? ' the song' : '')" $MainWindow
        if ($over) {
          Hide-UpNext
          Open-HomePage
          $music = Open-Other 'Music'
          (Wait-For 'the album' { Find-All 'Evening Tide*' 'ListItem' $music | Select-Object -First 1 } 30).GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
          Press (Find 'Play Slow Water' 'Button' $music)
          Start-Sleep -Seconds 3
          Close-Window $music
        }
        Choose-Card 'Lighthouse S01E01'
        $now = Get-Modes; $after = (Get-UpNext) -join ' / '
        Save-Picture "$modes, after$($over ? ' the song' : '')" $MainWindow
        Write-Line "  before: $modes | $rows"
        Write-Line "  after:  $now | $after"
        Assert ($now -eq $modes) "The buttons say '$now'."
        Assert ($after -eq $rows) 'Up Next is another one.'
      }
    }
  }
  Stop-Player
}

Scenario 'modes-private-folder' {
  if (-not $StandIn) { Skip 'Repeat and Shuffle of a private session, with a folder' $NoStandIn; return }
  foreach ($turn in @('Repeat off, Shuffle off', 'Repeat all, Shuffle on'), @('Repeat all, Shuffle on', 'Repeat off, Shuffle off'), @('Repeat off, Shuffle off', 'Repeat one, Shuffle off')) {
    Step "a folder with '$($turn[0])', and '$($turn[1])' in the session: the buttons say what plays" {
      Start-Walk
      Set-Modes $turn[0]
      Hide-UpNext
      Close-Media
      Switch-PrivateTo $true
      Choose-Card 'Lighthouse S01E01'
      Set-Modes $turn[1]
      Hide-UpNext
      Switch-PrivateTo $false -Playing
      Write-Line "  after the session: $(Get-Modes)"
      Choose-Card 'Lighthouse S01E01'
      $now = Get-Modes
      Write-Line "  after the click: $now | $((Get-UpNext) -join ' / ')"
      Save-Picture "after the click, $($turn[1])" $MainWindow
      Assert-Plays $now (Read-Behaviour 'Lighthouse S01E0*' 8) 8
      Assert ((Get-Modes) -eq $now) 'The buttons have changed while it played on.'
    }
  }
  Stop-Player
}

Scenario 'modes-private-waiting' {
  if (-not $StandIn) { Skip 'Repeat and Shuffle of a private session, with a video that waited' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    foreach ($turn in @('Repeat off, Shuffle off', 'Repeat all, Shuffle on'), @('Repeat all, Shuffle off', 'Repeat off, Shuffle on')) {
      foreach ($cleared in $false, $true) {
        Step "a video that waited with '$($turn[0])', and '$($turn[1])'$($cleared ? ' and an empty Up Next' : '') in the session: it plays as before" {
          Start-InWaitingVideo $server
          Start-Waiting
          Assert (Open-UpNext) 'Up Next has not opened.'
          Save-Modes
          Set-Modes $turn[0]
          $rows = (Get-UpNext) -join ' / '
          Hide-UpNext
          Stop-Player # a video that is closed by hand does not wait
          Start-Player
          Set-Size $MainWindow 1280 800
          Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
          Switch-PrivateTo $true
          Start-Waiting
          Set-Modes $turn[1]
          if ($cleared) {
            Press (Find-Id 'QueueFilesButton' $MainWindow); Start-Sleep -Milliseconds 700
            Press (Find 'Clear queue' 'MenuItem'); Start-Sleep -Milliseconds 700
          }
          Save-Picture "in the session, $($turn[1])$($cleared ? ', cleared' : '')" $MainWindow
          Hide-UpNext
          Switch-PrivateTo $false -Playing
          Choose-Card 'uicheck0001'
          if ($cleared) { # it is alone in front, and the queue comes back once it is closed
            $now = Get-Modes
            Write-Line "  after the click: $now"
            Hide-UpNext
            Close-Media
            Find 'You stopped in a YouTube video' 'Text' $MainWindow | Out-Null
            Start-Waiting
          }
          $now = Get-Modes; $after = (Get-UpNext) -join ' / '
          Save-Picture "after the click, $($turn[1])$($cleared ? ', cleared' : '')" $MainWindow
          Write-Line "  before: $($turn[0]) | $rows"
          Write-Line "  after:  $now | $after"
          Assert ($now -eq $turn[0]) "The buttons say '$now'."
          Assert (@($after -split ' / ').Count -eq 2) 'Up Next is another one.'
          Assert-Plays $now (Read-Behaviour 'The page of uicheck*' 3) 2
        }
      }
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

# --- the close of a player that is at work --------------------------------------------------------------------------
$Clips = Join-Path $env:TEMP 'ui-check-clips'
$Heavy = Join-Path $Media 'Heavy\A film that takes long.mkv'
$Busy = [System.Collections.Generic.List[object]]::new()
function Get-Everything { # where a save, a clip and the audio for Scribe are made
  @([Environment]::GetFolderPath('MyDocuments'), $Clips, (Join-Path $env:TEMP 'OkPlayer'), (Split-Path $Heavy) | Where-Object { Test-Path $_ } |
    ForEach-Object { Get-ChildItem $_ -Recurse -Force -File } | Where-Object FullName -notlike '*\OkPlayer\thumbs\*' | ForEach-Object FullName | Sort-Object)
}
function Close-AtWork([string]$What, [string[]]$Files) {
  $made = @(Get-Everything | Where-Object { $_ -notin $Files } | ForEach-Object { Split-Path $_ -Leaf })
  $tools = @(Get-Process ffmpeg, yt-dlp -ErrorAction Ignore | ForEach-Object Name)
  $watch = [Diagnostics.Stopwatch]::StartNew()
  [Desk]::PostMessage($MainWindow, 0x10, 0, 0) | Out-Null
  $ended = $Player.WaitForExit(25000)
  $took = $watch.Elapsed.TotalSeconds
  $script:Told = $Player.Id
  $left = @(Get-Everything | Where-Object { $_ -notin $Files }); $on = @(Get-Process ffmpeg, yt-dlp -ErrorAction Ignore | ForEach-Object Name)
  Write-Line ("  ${What}: at the close '$($made -join ', ')' and '$($tools -join ', ')'; closed in {0:n2} s; left '$($left -join ', ')' and '$($on -join ', ')'" -f $took)
  $Busy.Add([pscustomobject]@{ What = $What; Took = $took })
  Assert $ended 'The player did not end within 25 s.'
  Assert ($made.Count + $tools.Count -gt 0) 'Nothing was at work at the close.'
  Assert (-not $left) "Left behind: $($left -join ', ')."
  Assert (-not $on) "Still at work: $($on -join ', ')."
  Assert ($Player.ExitCode -eq 0) ('It ended with 0x{0:X8}.' -f $Player.ExitCode)
  Assert ($took -le 8) ('It took {0:n1} s.' -f $took)
}
Scenario 'closing-at-work' {
  if (-not $StandIn) { Skip 'the close of a player that is at work' $NoStandIn; return }
  New-Item -ItemType Directory -Force $Clips, (Split-Path $Heavy) | Out-Null
  & (Join-Path (Split-Path $App) 'ffmpeg.exe') -hide_banner -loglevel error -y -f lavfi -i 'testsrc2=size=1920x1080:rate=30' -f lavfi -i 'sine=440' -t 120 '-c:v' libx264 -preset ultrafast -crf 40 '-c:a' aac $Heavy
  if ($LASTEXITCODE) { throw 'The heavy film was not made.' }
  $address = (Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -match '^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)' } | Select-Object -First 1).IPAddress
  $silent = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Any, 0); $silent.Start() # takes the call, and never says a word
  $env:OKP_UI_CHECK_YOUTUBE = 'http://127.0.0.1:1'
  $text = { param($Id) $UIA::FromHandle($MainWindow).FindFirst($Descendants, [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)) }
  try {
    foreach ($turn in 1..3) {
      Step "$turn, nothing at work" {
        New-Profile
        Start-Player @($Heavy)
        Start-Sleep -Seconds 2
        $watch = [Diagnostics.Stopwatch]::StartNew()
        [Desk]::PostMessage($MainWindow, 0x10, 0, 0) | Out-Null
        Assert ($Player.WaitForExit(25000)) 'It did not end.'
        $Busy.Add([pscustomobject]@{ What = 'nothing at work'; Took = $watch.Elapsed.TotalSeconds })
        $script:Told = $Player.Id
      }
      foreach ($stage in 'the download', 'the chapters') {
        Step "$turn, Save Video, during $stage" {
          New-Profile
          Save-YtDlp 1 300
          Start-Player
          $files = Get-Everything
          Open-ByRightClick (Find 'A walk by the sea*' 'Button' $MainWindow)
          Press (Find 'Save Video…' 'MenuItem')
          $dialog = Wait-For 'the dialog of Windows' { [Desk]::WindowsOf($Player.Id) | Where-Object { [Desk]::ClassOf($_) -eq '#32770' } | Select-Object -First 1 } 20
          Start-Sleep -Seconds 1
          [Desk]::PostMessage((Find-Id '1' $dialog).Current.NativeWindowHandle, 0xF5, 0, 0) | Out-Null
          Wait-For $stage { $now = & $text 'StageText'; $now -and $now.Current.Name -match '\d' -and ($now.Current.Name -match 'chapters') -eq ($stage -match 'chapters') } 40 | Out-Null
          Start-Sleep -Milliseconds 300
          if ($turn -eq 1) { Save-Picture "Save Video, $stage" $MainWindow }
          Close-AtWork "Save Video, $stage" $files
        }
      }
      Step "$turn, the export of a clip" {
        New-Profile
        Start-Player @($Heavy)
        Start-Sleep -Seconds 1
        $files = Get-Everything
        Open-ByRightClick $UIA::FromHandle($MainWindow)
        Press (Find 'Export clip/GIF…' 'MenuItem')
        foreach ($field in @('StartBox', '0:00'), @('EndBox', '2:00')) { (Find-Id $field[0] $MainWindow).GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($field[1]) }
        Press (Find 'Export…' 'Button' $MainWindow)
        Wait-For 'the dialog of Windows' { [Desk]::WindowsOf($Player.Id) | Where-Object { [Desk]::ClassOf($_) -eq '#32770' } | Select-Object -First 1 } 20 | Out-Null
        Set-Clipboard (Join-Path $Clips "clip $turn.mp4")
        Start-Sleep -Seconds 2
        Send-Key 'Ctrl+A'; Send-Key 'Ctrl+V'; Start-Sleep -Milliseconds 300; Send-Key 'Enter'
        Wait-For 'the export' { (Get-ChildItem $Clips -Force -Filter '*.partial.*') -and (Get-Process ffmpeg -ErrorAction Ignore) } 20 | Out-Null
        Start-Sleep -Seconds 1
        if ($turn -eq 1) { Save-Picture 'the export of a clip' $MainWindow }
        Close-AtWork 'a clip' $files
      }
      foreach ($stage in 'the extraction', 'the upload') {
        Step "$turn, Send to Scribe, during $stage" {
          New-Profile
          @{ server = "https://${address}:$($silent.LocalEndpoint.Port)"; ip = '' } | ConvertTo-Json | Set-Content (Join-Path $Profiles 'scribe-lan.json')
          Start-Player @(Get-FilmPath $Films[0])
          Start-Sleep -Seconds 1
          $files = Get-Everything
          Open-ByRightClick $UIA::FromHandle($MainWindow)
          Press (Find 'Send to Scribe…' 'MenuItem')
          $window = Wait-Window 'Send to Scribe'
          Press (Find 'Send' 'Button' $window)
          if ($stage -like '*extraction') { Wait-For 'the extraction' { (Get-Process ffmpeg -ErrorAction Ignore) -and (Get-ChildItem (Join-Path $env:TEMP 'OkPlayer\scribe') -ErrorAction Ignore) } 15 | Out-Null }
          else { Find 'Sending the audio*' 'Text' $window -Seconds 40 | Out-Null; Start-Sleep -Milliseconds 700 }
          if ($turn -eq 1 -and $stage -like '*upload') { Save-Picture "Send to Scribe, $stage" $window }
          Close-AtWork "Scribe, $stage" $files
        }
      }
    }
    foreach ($group in $Busy | Group-Object What) { Write-Line ("CLOSE $($group.Name): $(@($group.Group | ForEach-Object { '{0:n2}' -f $_.Took }) -join ', ') s") }
  } finally { $silent.Stop(); $env:OKP_UI_CHECK_YOUTUBE = $null; Remove-Item $Heavy -ErrorAction Ignore }
}

# --- the words after Remove for files that are missing ----------------------------------------------------------------
Scenario 'missing-words' {
  $away = Join-Path $Media 'Films\Moved Away.mkv'
  try {
    foreach ($look in $Looks) {
      $where = Get-LookName $look
      foreach ($back in $true, $false) {
        Step "${where}: $($back ? 'the file is back while the question is open' : 'the file is removed from History')" {
          Set-TextSize $look.Size
          if (Test-Path $away) { Remove-Item $away }
          New-Profile -Theme $look.Theme
          Start-Player
          Set-Size $MainWindow $look.Width $look.Height
          Close-Notice
          Press (Find 'History' 'Button' $MainWindow)
          Press (Find 'Show missing 1' 'Button' $MainWindow)
          Press (Find 'Show as list' 'Button' $MainWindow)
          Press (Find-Id 'RemoveMissingButton' $MainWindow)
          Find 'Remove 1 missing file from history?' '' $MainWindow | Out-Null
          if (-not $back) { Save-Picture "$where, the question" $MainWindow }
          if ($back) { Copy-Item (Get-FilmPath $Films[0]) $away }
          $words = $back ? 'Nothing removed: the files may still be there' : 'Missing files removed from history'
          Press (Find 'Remove' 'Button' $MainWindow)
          $said = Find $words 'Text' $MainWindow -Seconds 6
          $box = $said.Current.BoundingRectangle
          Save-Picture "$where, $($back ? 'the file is back' : 'removed')" $MainWindow
          $frame = [Desk]::FrameOf($MainWindow)
          Write-Line "  the words at $box in $($frame.Left),$($frame.Top) to $($frame.Right),$($frame.Bottom)"
          Assert ($box.Left -ge $frame.Left + 16 -and $box.Right -le $frame.Right - 16 -and $box.Height -gt 10) "The words do not fit: $box."
          Start-Sleep -Seconds 2
          Assert ((Read-History).ContainsKey($away) -eq $back) "Its entry is $($back ? 'gone' : 'still there')."
        }
      }
    }
  } finally { Stop-Player; Remove-ItemProperty $Access TextScaleFactor -ErrorAction Ignore; if (Test-Path $away) { Remove-Item $away } }
}

# After a private session: the way back to the video, and what is there once the film that was added has gone.
Scenario 'queue-after-choice' {
  if (-not $StandIn) { Skip 'the queue after the video is chosen' $NoStandIn; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  $kept = Join-Path $env:RUNNER_TEMP 'kept.mkv'
  Copy-Item (Get-FilmPath $Films[1]) $kept -Force
  $script:Ends = @{}
  try {
    foreach ($end in 'closed', 'in the Trash') {
      foreach ($way in 'no session', 'the card', 'the bar') {
        Step "${way}, and the film that was added is $end" {
          Start-InWaitingVideo $server
          if ($way -ne 'no session') { Switch-PrivateTo $true }
          Start-Waiting
          if ($way -ne 'no session') { Switch-PrivateTo $false -Playing }
          Get-PlayingTime | Out-Null
          Press (Find 'Home' 'Button' $MainWindow); Start-Sleep -Milliseconds 700
          (Find "$($Films[1])*" 'Button' $MainWindow).SetFocus(); Send-Key 'Menu'
          Press (Find 'Play Next' 'MenuItem')
          Start-Sleep -Seconds 1
          $all = @(Find-All 'Return to video*' 'Button' $MainWindow | ForEach-Object { $_.Current.Name })
          Write-Line "  the ways back: '$($all -join "', '")'"
          Press ($way -eq 'the card' ? (Find 'Return to video, *' 'Button' $MainWindow) : (Find 'Return to video' 'Button' $MainWindow))
          Start-Sleep -Seconds 1
          [Desk]::SetForegroundWindow($MainWindow) | Out-Null
          Send-Key 'PageDown'
          Find "$($Films[1])*" 'Text' $MainWindow -Seconds 15 | Out-Null
          Start-Sleep -Seconds 2
          if ($end -eq 'closed') { Close-Media } else {
            Get-PlayingTime | Out-Null
            Press (Find 'Home' 'Button' $MainWindow)
            Press (Find 'History' 'Button' $MainWindow)
            Press (Find "More, $($Films[1])" 'Button' $MainWindow)
            Press (Find 'Move to Trash…' 'MenuItem')
            Press (Find 'Move to Trash' 'Button' $MainWindow)
            Find 'Moved to Trash*' 'Text' $MainWindow | Out-Null
            Press (Find 'Home' 'Button' $MainWindow)
          }
          Start-Sleep -Seconds 2
          $waits = Test-Shown 'You stopped in a YouTube video' 'Text' $MainWindow
          $what = $waits ? "waits: $((Get-Waiting).Rows)" : 'nothing waits'
          Save-Picture "$way, $end" $MainWindow
          Write-Line "  ${way}, ${end}: $what"
          $Ends["$way, $end"] = $what
          if ($way -eq 'the bar') { Assert $waits 'The queue from before the session is gone, and the viewer has not chosen the video.' }
          if ($way -eq 'the card') { Assert ($what -eq $Ends["no session, $end"]) 'A video that was chosen ends otherwise than one without a session.' }
        }
        if (-not (Test-Path (Get-FilmPath $Films[1]))) { Copy-Item $kept (Get-FilmPath $Films[1]) }
      }
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null; Copy-Item $kept (Get-FilmPath $Films[1]) -Force }
}

if ($MyInvocation.InvocationName -eq '.') { return } # the update check takes the functions alone

$counts = $Journal | Group-Object Result -NoElement | ForEach-Object { "$($_.Count) $($_.Name)" }
Write-Line "Steps: $($counts -join ', ')"
ConvertTo-Json @($Journal) | Set-Content (Join-Path $Out 'journal.json')
if ($env:GITHUB_STEP_SUMMARY) {
  $rows = $Journal | ForEach-Object { "| $($_.Scenario) | $($_.Step) | $($_.Result) | $($_.Why -replace '\|', '/') | $($_.Picture) |" }
  @('| Scenario | Step | Result | Why | Picture |', '|---|---|---|---|---|') + $rows | Add-Content $env:GITHUB_STEP_SUMMARY
}
if (-not $Journal.Count) { # a walk that has seen nothing says nothing
  Write-Line "FAIL no scenario fits '$($Only -join "', '")'."
  exit 1
}
$reasons = @{ 'stand-in' = $NoStandIn; 'google' = $NoGoogle; 'engine' = 'The engine has started here.' }
$allowed = @(foreach ($name in $MaySkip) { if (-not $reasons[$name]) { throw "'$name' is no reason to skip." }; $reasons[$name] })
$unseen = @($Journal | Group-Object Scenario | Where-Object {
    -not ($_.Group | Where-Object Result -ne 'not checked') -and ($_.Group | Where-Object Why -notin $allowed)
  })
foreach ($one in $unseen) { Write-Line "FAIL $($one.Name) was skipped as a whole: $($one.Group[0].Why)" }
if ($unseen -or ($Journal | Where-Object Result -eq 'failed')) { exit 1 }
exit 0 # else the code of the last program, which is not ours

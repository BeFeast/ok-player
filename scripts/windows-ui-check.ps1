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
  # Only the scenarios whose name matches this wildcard.
  [string]$Only = '*',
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
$Media = Join-Path ([IO.Path]::GetTempPath()) 'ok-player-ui-check'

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
$Player = $null

function Write-Line([string]$Text) {
  $line = '{0:HH:mm:ss} {1}' -f [DateTime]::UtcNow, $Text
  Write-Host $line
  Add-Content (Join-Path $Out 'journal.txt') $line
}

function Step([string]$What, [scriptblock]$Do) {
  $watch = [Diagnostics.Stopwatch]::StartNew()
  $why = ''
  try { . $Do | Out-Null } catch { $why = $_.Exception.Message -replace '\s+', ' '; $at = $_.InvocationInfo.ScriptLineNumber }
  if ($why) {
    $why = "$why (line $at)"
    try { Save-Picture "FAILED $What" -Screen; Save-Tree "FAILED $What" } catch { Write-Line "  no picture: $($_.Exception.Message)" }
  }
  $Journal.Add([pscustomobject]@{ Scenario = $Scenario; Step = $What; Passed = -not $why; Why = $why; Picture = $script:LastPicture })
  Write-Line ('{0} {1} | {2} ({3:n1} s){4}' -f ($why ? 'FAIL' : 'ok  '), $Scenario, $What, $watch.Elapsed.TotalSeconds, ($why ? ": $why" : ''))
}

function Assert($Condition, [string]$Message) { if (-not $Condition) { throw $Message } }

function Wait-For([string]$What, [scriptblock]$Look, [double]$Seconds = 10) {
  $until = [DateTime]::UtcNow.AddSeconds($Seconds)
  while ($true) {
    $found = $null
    try { $found = & $Look } catch [System.Windows.Automation.ElementNotAvailableException] { }
    if ($found) { return $found }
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
  Start-Sleep -Milliseconds 400 # let an animation end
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
  if ($Name -notlike $Only) { return }
  $script:Scenario = $Name
  Write-Line "---- $Name"
  try { . $Do } catch {
    $Journal.Add([pscustomobject]@{ Scenario = $Name; Step = '(the scenario itself)'; Passed = $false; Why = $_.Exception.Message; Picture = '' })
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

function Reset-Profile {
  foreach ($folder in $Profiles, $LocalData) {
    if (Test-Path $folder) { Remove-Item $folder -Recurse -Force }
  }
  New-Item -ItemType Directory -Force $Profiles | Out-Null
}

# --- the run -----------------------------------------------------------------------------------------------------
Write-Line "Windows $([Environment]::OSVersion.Version), app $((Get-Item $App).VersionInfo.ProductVersion)"
Write-Line "Screen: $([Desk]::Resolution(1920, 1080)); now $([System.Windows.Forms.SystemInformation]::VirtualScreen)"
New-Item -ItemType Directory -Force $Media | Out-Null

Scenario 'first-run' {
  Reset-Profile
  Start-Player
  Step 'the player opens' {
    Save-Picture 'first start'
    Save-Tree 'first start'
  }
}

$failed = @($Journal | Where-Object { -not $_.Passed })
Write-Line "$($Journal.Count) steps, $($failed.Count) failed"
$Journal | ConvertTo-Json -AsArray | Set-Content (Join-Path $Out 'journal.json')
if ($failed) { exit 1 }

#requires -Version 7
<#
.SYNOPSIS
  Update an installed, published Windows version to new packages as a viewer does, and compare the viewer's files.
.DESCRIPTION
  Installs the old Setup.exe, watches two films, changes settings, a shortcut and file types, and lets the player find
  the new version by its own update check, download it and restart into it. Then it installs the old version over the
  new one and updates once more. The address the player asks for updates is answered on this machine: a line in the
  hosts file and a certificate made here. So it runs on a throwaway machine only (CI=true).

  The steps, pictures and journal are those of windows-ui-check.ps1.
#>
param(
  [Parameter(Mandatory)] [string]$Old,         # a folder with the published Setup.exe and full package
  [Parameter(Mandatory)] [string]$New,         # a folder with the new packages, at any depth
  [Parameter(Mandatory)] [string]$SilentVideo, # a folder with silent-video-old and silent-video-new
  [Parameter(Mandatory)] [ValidateSet('full', 'delta')] [string]$Package,
  [Parameter(Mandatory)] [string]$Out,
  [string]$Scenarios = '*'
)
$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true') { throw 'This installs the player and changes the hosts file. It runs on a throwaway machine only.' }
$FeedHost = 'befeast.github.io'
$Install = Join-Path $env:LOCALAPPDATA 'OkPlayer'
$Installed = Join-Path $Install 'current\OkPlayer.exe'
$Data = Join-Path $env:APPDATA 'OkPlayer'
foreach ($folder in $Install, $Data) { if (Test-Path $folder) { throw "This machine is not clean: $folder" } }

# --- the packages -------------------------------------------------------------------------------------------------
$Work = (New-Item -ItemType Directory -Force (Join-Path $env:RUNNER_TEMP 'upgrade')).FullName
$OldSetup = (Get-Item (Join-Path $Old 'OkPlayer-win-Setup.exe')).FullName
$OldFull = @(Get-ChildItem $Old -Filter '*-full.nupkg')[0]
$NewFull = @(Get-ChildItem $New -Recurse -Filter '*-full.nupkg' | Where-Object Name -NE $OldFull.Name)[0]
$OldVersion = $OldFull.Name -replace '^OkPlayer-|-full\.nupkg$', ''
$NewVersion = $NewFull.Name -replace '^OkPlayer-|-full\.nupkg$', ''
foreach ($side in @{ Name = 'old'; File = $OldFull }, @{ Name = 'new'; File = $NewFull }) {
  $unpacked = Join-Path $Work $side.Name
  [IO.Compression.ZipFile]::ExtractToDirectory($side.File.FullName, $unpacked)
}

# --- the update address, answered here ----------------------------------------------------------------------------
$Site = Join-Path $Work 'site'
$Feed = New-Item -ItemType Directory -Force (Join-Path $Site 'ok-player\updates\win')
function Get-Asset([IO.FileInfo]$File, [string]$Version, [string]$Type) {
  [ordered]@{ PackageId = 'OkPlayer'; Version = $Version; Type = $Type; FileName = "https://$FeedHost/ok-player/updates/win/$($File.Name)"
    SHA1 = (Get-FileHash $File -Algorithm SHA1).Hash; SHA256 = (Get-FileHash $File -Algorithm SHA256).Hash; Size = $File.Length }
}
$OldAssets = @(Get-Asset $OldFull $OldVersion 'Full')
$NewAssets = @(Get-Asset $NewFull $NewVersion 'Full')
Copy-Item $OldFull, $NewFull $Feed
if ($Package -eq 'delta') {
  $delta = Join-Path $Feed "OkPlayer-$NewVersion-delta.nupkg"
  $made = @(Get-ChildItem $New -Recurse -Filter "OkPlayer-$NewVersion-delta.nupkg")
  if ($made) { Copy-Item $made[0] $delta }
  else { # a run from before the release lane made one
    & (Join-Path $env:USERPROFILE '.dotnet\tools\vpk.exe') delta generate --base $OldFull.FullName --new $NewFull.FullName --output $delta
    if ($LASTEXITCODE -ne 0) { throw "vpk delta ended with $LASTEXITCODE." }
  }
  $DeltaFrom = $made ? 'the one of the run' : 'made here'
  $NewAssets += Get-Asset (Get-Item $delta) $NewVersion 'Delta'
}
function Set-Feed([switch]$WithNew) {
  @{ Assets = @($WithNew ? ($NewAssets + $OldAssets) : $OldAssets) } | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $Feed 'releases.win.json')
}
Set-Feed

$key = [Security.Cryptography.RSA]::Create(2048)
$request = [Security.Cryptography.X509Certificates.CertificateRequest]::new("CN=$FeedHost", $key, 'SHA256', [Security.Cryptography.RSASignaturePadding]::Pkcs1)
$names = [Security.Cryptography.X509Certificates.SubjectAlternativeNameBuilder]::new()
$names.AddDnsName($FeedHost)
$request.CertificateExtensions.Add($names.Build())
$certificate = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddDays(-1), [DateTimeOffset]::UtcNow.AddDays(2))
$pem = Join-Path $Work 'feed.pem'
"$($certificate.ExportCertificatePem())`n$($key.ExportPkcs8PrivateKeyPem())`n" | Set-Content $pem -Encoding ascii
$roots = [Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
$roots.Open('ReadWrite'); $roots.Add([Security.Cryptography.X509Certificates.X509Certificate2]::new($certificate.RawData)); $roots.Close()
Add-Content (Join-Path $env:SystemRoot 'System32\drivers\etc\hosts') "`r`n127.0.0.1 $FeedHost"
$served = Join-Path $Work 'served.txt'
$server = Join-Path $Work 'feed.py'
@'
import functools, http.server, ssl, sys
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
server = http.server.ThreadingHTTPServer(("127.0.0.1", 443), handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[2])
server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
server.serve_forever()
'@ | Set-Content $server
$FeedServer = Start-Process python -ArgumentList '-u', "`"$server`"", "`"$Site`"", "`"$pem`"" -PassThru -WindowStyle Hidden -RedirectStandardError $served
$answer = $null
foreach ($try in 1..30) { # Python takes its time on a fresh machine
  Start-Sleep -Seconds 1
  try { $answer = Invoke-RestMethod "https://$FeedHost/ok-player/updates/win/releases.win.json"; break }
  catch { if ($try -eq 30) { throw } }
}
if ($answer.Assets[0].FileName -ne $OldAssets[0].FileName) { throw 'The update address is not answered here.' }

# --- the steps of the other check ---------------------------------------------------------------------------------
$OutHere = $Out
. (Join-Path $PSScriptRoot 'windows-ui-check.ps1') -App (Join-Path $Work 'new\lib\app\OkPlayer.exe') -Out $OutHere -Only 'only its functions'
$Only = @($Scenarios -split ',')
$App = $Installed
New-NetFirewallRule -DisplayName 'OK Player upgrade check' -Direction Outbound -Program $Installed -Action Block | Out-Null
Write-Line "From $OldVersion to $NewVersion by the $Package package$($Package -eq 'delta' ? ", $DeltaFrom" : '')"
$One = Get-FilmPath $Films[0]
$Two = Get-FilmPath $Films[1]
$State = @{}

# One that was not started here. The update starts the player without a window first, for its own ends.
function Adopt-Player([string]$What, [double]$Seconds = 60, [int]$Not = 0) {
  $script:Player = $null
  $found = Wait-For $What {
    Get-Process OkPlayer -ErrorAction Ignore | Where-Object {
      $_.Path -eq $Installed -and $_.Id -ne $Not -and ([Desk]::WindowsOf($_.Id) | Where-Object { [Desk]::ClassOf($_) -eq 'WinUIDesktopWin32WindowClass' })
    } | Select-Object -First 1
  } $Seconds
  $found.Handle | Out-Null # so that its exit code can be read later
  $script:Player = $found
  $script:MainWindow = Get-AppWindows | Select-Object -First 1
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  Start-Sleep -Seconds 2
}

# A start of its own: nothing runs any more, and the log is only of this one.
function Start-Fresh([string[]]$Arguments = @()) { Stop-Player; Save-Logs; Start-Player $Arguments }

# So that the installed player can play here: see the workflow.
function Set-SilentVideo([string]$Version) { Copy-Item (Join-Path $SilentVideo "silent-video-$Version\OkPlayer.Render.dll") (Split-Path $Installed) -Force }

function Open-Settings([string]$Page) {
  [Desk]::SetForegroundWindow($MainWindow) | Out-Null
  [Desk]::Key(0x11, $false, $false); [Desk]::Key(0xBC, $false, $false); [Desk]::Key(0xBC, $true, $false); [Desk]::Key(0x11, $true, $false)
  $window = Wait-Window 'Settings*'
  Select-Page $Page $window
  $window
}

function Read-Settings { Get-Content (Join-Path $Data 'settings.json') -Raw | ConvertFrom-Json -AsHashtable }

# A row of the shortcuts: the buttons in it, from the left. The first is the shortcut.
function Get-ShortcutButtons([string]$Action, [IntPtr]$Window) {
  $label = Find $Action 'Text' $Window
  $middle = $label.Current.BoundingRectangle.Y + $label.Current.BoundingRectangle.Height
  @(Find-All '' 'Button' $Window | Where-Object { $box = $_.Current.BoundingRectangle; -not $box.IsEmpty -and $box.Y -le $middle -and $box.Bottom -ge $middle -and $box.X -gt $label.Current.BoundingRectangle.X } |
    Sort-Object { $_.Current.BoundingRectangle.X })
}

# Every value of a JSON file by its path.
function Get-Values($Node, [string]$At = '') {
  if ($Node -is [Collections.IDictionary]) { foreach ($key in $Node.Keys) { Get-Values $Node[$key] "$At/$key" } }
  elseif ($Node -is [Collections.IList]) { for ($i = 0; $i -lt $Node.Count; $i++) { Get-Values $Node[$i] "$At[$i]" } }
  else { [pscustomobject]@{ At = $At; Value = "$Node" } }
}

function Save-Data([string]$Name) {
  $to = Join-Path $Out "profile-$Name"
  Copy-Item $Data $to -Recurse
  Write-Line "  $Name`: $((Get-ChildItem $Data -File | Sort-Object Name | ForEach-Object { "$($_.Name) $($_.Length)" }) -join ', '); posters $(@(Get-ChildItem (Join-Path $Data 'posters') -File -ErrorAction Ignore).Count)"
}

# What the later copy lacks or has otherwise. What is new in it is only written down.
function Compare-Data([string]$Before, [string]$After, [string[]]$Expected = @()) {
  $wrong = @()
  $from = Join-Path $Out "profile-$Before"; $to = Join-Path $Out "profile-$After"
  foreach ($file in Get-ChildItem $from -File -Recurse) {
    $name = [IO.Path]::GetRelativePath($from, $file.FullName)
    $other = Join-Path $to $name
    if (-not (Test-Path $other)) { $wrong += "$name is gone"; continue }
    if ($file.Extension -ne '.json') { if ((Get-FileHash $file).Hash -ne (Get-FileHash $other).Hash) { $wrong += "$name is another file" }; continue }
    $then = @(Get-Values (Get-Content $file -Raw | ConvertFrom-Json -AsHashtable))
    $now = @{}; Get-Values (Get-Content $other -Raw | ConvertFrom-Json -AsHashtable) | ForEach-Object { $now[$_.At] = $_.Value }
    foreach ($value in $then) {
      $at = "$name$($value.At)"
      $change = if (-not $now.ContainsKey($value.At)) { "$at is gone (was '$($value.Value)')" } elseif ($now[$value.At] -cne $value.Value) { "$at was '$($value.Value)', is '$($now[$value.At])'" }
      if ($change) { if ($Expected | Where-Object { $at -like $_ }) { Write-Line "  expected: $change" } else { $wrong += $change } }
      $now.Remove($value.At)
    }
    foreach ($more in $now.Keys) { Write-Line "  new: $name$more = $($now[$more])" }
  }
  foreach ($line in $wrong) { Write-Line "  LOST OR CHANGED: $line" }
  Assert ($wrong.Count -eq 0) "$($wrong.Count) lost or changed: $($wrong -join '; ')"
}

function Get-Places { $history = Read-History; "$([Math]::Round($history[$One].Position, 1)) and $([Math]::Round($history[$Two].Position, 1))" }

# A film, up to a place a viewer would want back. Returns the place it began at.
function Watch([string]$Film, [int]$Forward) {
  Start-Fresh @($Film)
  $engine = Get-Engine
  Assert ($engine -eq 'ready') "It cannot play: $engine"
  Start-Sleep -Seconds 2
  $began = Get-PlayingTime
  if ($Forward) { Step-Forward $Forward }
  Start-Sleep -Seconds 3
  Save-Picture 'the film'
  Stop-Player
  Save-Logs
  $began
}

function Get-Links {
  $shell = New-Object -ComObject WScript.Shell
  foreach ($folder in 'Desktop', 'Programs', 'CommonDesktopDirectory', 'CommonPrograms') {
    Get-ChildItem ([Environment]::GetFolderPath($folder)) -Recurse -Filter '*OK Player*.lnk' -ErrorAction Ignore |
      ForEach-Object { [pscustomobject]@{ Path = $_.FullName; Target = $shell.CreateShortcut($_.FullName).TargetPath } }
  }
}

function Assert-Installed([string]$Version, [string]$Unpacked) {
  $is = (Get-Item $Installed).VersionInfo.ProductVersion
  Assert ($is -like "$Version*") "The installed file is $is and not $Version."
  $entries = @(Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
      'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction Ignore | Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -like 'OK Player*' })
  Write-Line "  installed apps: $(($entries | ForEach-Object { "$($_.DisplayName) $($_.DisplayVersion)" }) -join '; ')"
  Write-Line "  in the folder: $((Get-ChildItem $Install | ForEach-Object Name) -join ', '); packages: $((Get-ChildItem (Join-Path $Install 'packages') -ErrorAction Ignore | ForEach-Object Name) -join ', ')"
  Assert ($entries.Count -eq 1) "There are $($entries.Count) entries among the installed apps."
  Assert ($entries[0].DisplayVersion -eq ($Version -replace '-.*$', '')) "Windows lists $($entries[0].DisplayVersion)."
  $links = @(Get-Links)
  Write-Line "  shortcuts: $(($links | ForEach-Object { "$(Split-Path $_.Path) -> $($_.Target)" }) -join '; ')"
  Assert ($links.Count -gt 0) 'There is no shortcut.'
  foreach ($link in $links) { Assert (Test-Path $link.Target) "$($link.Path) points to nothing: $($link.Target)" }
  # Every file as it is in the package, and nothing left of the other version.
  $source = Join-Path $Work "$Unpacked\lib\app"
  $there = @{}; Get-ChildItem (Split-Path $Installed) -Recurse -File | ForEach-Object { $there[[IO.Path]::GetRelativePath((Split-Path $Installed), $_.FullName)] = $_ }
  $bad = @(foreach ($file in Get-ChildItem $source -Recurse -File | Where-Object Name -NotIn 'OkPlayer_ExecutionStub.exe', 'Squirrel.exe') { # the update's own
      $name = [IO.Path]::GetRelativePath($source, $file.FullName)
      if (-not $there[$name]) { "$name is missing" } elseif ($there[$name].Length -ne $file.Length -or (Get-FileHash $there[$name]).Hash -ne (Get-FileHash $file).Hash) { "$name differs" }
      $there.Remove($name)
    }) + @($there.Keys | Where-Object { $_ -ne 'sq.version' } | ForEach-Object { "$_ is not of this version" })
  Write-Line "  files: $($bad.Count ? ($bad -join '; ') : 'as in the package')"
  Assert ($bad.Count -eq 0) "The files are not those of the package: $(($bad | Select-Object -First 10) -join '; ')"
}

# By the command Windows has for the file type. The double click itself is not shown here: this Windows gives films to
# its own player until the viewer has chosen another in its settings.
function Assert-OpensFile([string]$File) {
  $command = (Get-ItemProperty 'HKCU:\Software\Classes\OkPlayer.MediaFile\shell\open\command').'(default)'
  Write-Line "  the file type opens with $command"
  Assert ($command -eq "`"$Installed`" `"%1`"") "The file type opens with $command."
  Stop-Player; Save-Logs
  $parts = [regex]::Match($command, '^"([^"]+)" "%1"$')
  Start-Process $parts.Groups[1].Value "`"$File`""
  Adopt-Player 'the player, started by a file' 25
  Wait-For 'the file in the log' { (Read-Logs) -match 'launch target: file=True' } 15 | Out-Null
  Save-Picture 'opened by a file'
}

function Update-ByBanner([string]$Unpacked) {
  Set-Feed -WithNew
  Start-Fresh
  $was = $Player.Id
  $button = Find 'Restart now' 'Button' $MainWindow -Seconds 240
  Write-Line "  the bar says: $((Find-All 'Update ready*' 'Text' $MainWindow | ForEach-Object { $_.Current.Name }) -join ', ')"
  Save-Picture 'the update is ready'
  try { Press $button } catch { Write-Line "  the answer to the press did not come: $($_.Exception.InnerException.Message)" } # the player is already on its way out
  Adopt-Player 'the player after the restart' 180 $was
  Save-Picture 'after the restart'
  Assert-Installed $NewVersion $Unpacked
}

# --- the run -------------------------------------------------------------------------------------------------------
Scenario '1-old-version' {
  Step 'Setup of the old version installs it' {
    $setup = Start-Process $OldSetup '--silent' -PassThru -Wait
    Assert ($setup.ExitCode -eq 0) "Setup ended with $($setup.ExitCode)."
    Assert-Installed $OldVersion 'old'
  }
  Step 'it opens' { Start-Fresh; Write-Line "  the engine: $(Get-Engine)"; Save-Picture 'first start'; Stop-Player; Save-Logs }
  Set-SilentVideo 'old'
  Step 'two films are watched to a place' {
    Watch $One 5 | Out-Null
    Watch $Two 3 | Out-Null
    Write-Line "  the places: $(Get-Places)"
    $history = Read-History
    Assert ($history[$One].Position -gt 20 -and $history[$Two].Position -gt 15) 'The places are too near the start.'
  }
  Step 'a bookmark in the first film' {
    Start-Fresh @($One); Start-Sleep -Seconds 3
    $frame = [Desk]::FrameOf($MainWindow)
    [Desk]::Move([int](($frame.Left + $frame.Right) / 2), [int](($frame.Top + $frame.Bottom) / 2)); [Desk]::Mouse(0x8); [Desk]::Mouse(0x10)
    Press (Find 'Add bookmark here' 'MenuItem' -Seconds 5)
    Start-Sleep -Seconds 1
    Stop-Player
    Assert ((Read-History)[$One].Bookmarks.Count -eq 1) 'There is no bookmark.'
  }
  Start-Fresh
  Step 'three settings' {
    $window = Open-Settings 'Playback'
    Press (Find-Id 'Skip10' $window)
    Select-Page 'Appearance' $window; Press (Find-Id 'ThemeDarkBtn' $window)
    Select-Page 'Audio' $window; Press (Find-Id 'Vol75' $window)
    Start-Sleep -Seconds 1
    $settings = Read-Settings
    Assert ($settings.playback.skip_step_seconds -eq 10 -and $settings.appearance.theme -eq 'Dark' -and $settings.playback.volume -eq 75) 'They are not in the file.'
    Save-Picture 'the settings' $window
    Close-Window $window
  }
  Step 'a shortcut of the viewer: K mutes' {
    $window = Open-Settings 'Shortcuts'
    Set-Field 'ShortcutSearch' 'mute' $window
    Start-Sleep -Milliseconds 700
    Press (Get-ShortcutButtons 'Mute' $window)[0]
    Start-Sleep -Milliseconds 500
    Send-Key 'K'
    Start-Sleep -Seconds 1
    Save-Picture 'the shortcut' $window
    Write-Line "  the file has: $((Read-Settings).advanced.keybindings -replace '\s+', ' ')"
    Assert ((Read-Settings).advanced.keybindings -match 'mute') 'It is not in the file.'
    Close-Window $window
  }
  Step 'the player is chosen for .mkv and .mp3' {
    $window = Open-Settings 'Integration'
    foreach ($type in '.mkv', '.mp3') { (Find $type 'CheckBox' $window).GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle(); Start-Sleep -Milliseconds 400 }
    Save-Picture 'the file types' $window
    foreach ($type in '.mkv', '.mp3') { Assert ((Get-ItemProperty "HKCU:\Software\Classes\$type").'(default)' -eq 'OkPlayer.MediaFile') "$type is not the player's." }
    Close-Window $window
  }
  Step 'the command of the file type opens a film' { Assert-OpensFile $One }
  Stop-Player
  Step 'History shows both films' {
    Start-Fresh
    Save-Picture 'Home before'
    foreach ($name in $Films[0], $Films[1]) { Find $name 'Text' $MainWindow | Out-Null }
  }
  Stop-Player
  Save-Data '1-old'
}

Scenario '2-update' {
  Step 'the old version finds the new one, and Restart now brings it' { Update-ByBanner 'new' }
  Step 'what was asked of the update address' {
    $asked = @(Get-Content $served | Where-Object { $_ -match 'GET' } | ForEach-Object { $_ -replace '^.*"GET /ok-player/updates/win/([^? ]+)[^"]*" (\d+).*$', '$1 $2' })
    Write-Line "  asked for: $(($asked | Group-Object | ForEach-Object { "$($_.Count) x $($_.Name)" }) -join ', ')"
    Assert ($asked -match "$([regex]::Escape($NewVersion))-$Package\.nupkg 200") "The $Package package was not asked for."
    if ($Package -eq 'delta') { Assert (-not ($asked -match "$([regex]::Escape($NewVersion))-full\.nupkg")) 'The delta did not do: the full package was loaded too.' }
  }
  Step 'Home shows both films' { foreach ($name in $Films[0], $Films[1]) { Find $name 'Text' $MainWindow | Out-Null }; Save-Picture 'Home after' }
  Stop-Player
  Save-Data '2-new'
  Step 'the update alone changed nothing of the viewer' { Compare-Data '1-old' '2-new' }
}

Scenario '3-new-version' {
  Step 'it starts again, is up to date and leaves no process' {
    Start-Fresh
    $window = Open-Settings 'About'
    Start-Sleep -Seconds 5
    Save-Picture 'About' $window
    Write-Line "  About says: $((Find-Id 'AboutUpdateStatus' $window).Current.Name)"
    Assert (-not (Test-Shown 'Restart now' 'Button' $MainWindow)) 'It offers the same update again.'
    Close-Window $window
    Stop-Player
    Start-Sleep -Seconds 2
    $left = @(Get-Process OkPlayer, Update, yt-dlp, deno -ErrorAction Ignore)
    Assert ($left.Count -eq 0) "Still running: $(($left | ForEach-Object Name) -join ', ')."
  }
  Step 'its shortcut opens it' {
    $link = @(Get-Links)[0]
    Start-Process $link.Path
    Adopt-Player 'the player, started by its shortcut' 30
    Stop-Player
  }
  Step 'the command of the file type opens a film in it' { Assert-OpensFile $One }
  Stop-Player
  Start-Fresh
  Step 'Settings shows what the viewer chose' {
    $window = Open-Settings 'Shortcuts'
    Set-Field 'ShortcutSearch' 'mute' $window
    Start-Sleep -Milliseconds 700
    Save-Picture 'the shortcut' $window
    $button = (Get-ShortcutButtons 'Mute' $window)[0]
    $texts = @($button.Current.Name) + @($button.FindAll($Descendants, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { $_.Current.Name })
    Write-Line "  Mute: $($texts -join ' | ')"
    Assert ($texts -match '^K$|\bK\b') "Mute has $($texts -join ', ')."
    foreach ($page in 'Playback', 'Appearance', 'Audio', 'Integration') { Select-Page $page $window; Save-Picture $page $window }
    foreach ($type in '.mkv', '.mp3') { Assert ((Find $type 'CheckBox' $window).GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Current.ToggleState -eq 'On') "$type is not ticked." }
    Close-Window $window
  }
  Step 'History has both films' {
    Press (Find 'History' 'Button' $MainWindow)
    foreach ($name in $Films[0], $Films[1]) { Find $name 'Text' $MainWindow | Out-Null }
    Save-Picture 'History'
  }
  Step 'nothing of the viewer changed by this' { Stop-Player; Save-Data '3-used'; Compare-Data '1-old' '3-used' @('history.json*LastOpenedUtc') }
  Set-SilentVideo 'new'
  Step 'both films go on from their places' {
    foreach ($film in $One, $Two) {
      $place = (Read-History)[$film].Position
      $began = Watch $film 0
      Write-Line "  $(Split-Path $film -Leaf): saved $([Math]::Round($place, 1)), played from about $began"
      Assert ($began -ge $place - 3 -and $began -le $place + 15) "It began at $began and not at $place."
    }
  }
  Start-Fresh
  Step 'things only the new version has: another palette, a saved playlist' {
    $window = Open-Settings 'Appearance'
    Press (Find-Id 'PaletteRivieraBtn' $window)
    Start-Sleep -Seconds 1
    Save-Picture 'Riviera' $window
    Close-Window $window
    Stop-Player
    New-Playlists
  }
  Stop-Player
  Save-Data '3-new'
}

Scenario '4-back-to-the-old' {
  Set-Feed
  Step 'Setup of the old version over the new one' {
    $setup = Start-Process $OldSetup '--silent' -PassThru -Wait
    Write-Line "  Setup ended with $($setup.ExitCode)"
    Assert-Installed $OldVersion 'old'
  }
  Set-SilentVideo 'old'
  Step 'it opens on the files of the new version' {
    Start-Fresh
    foreach ($name in $Films[0], $Films[1]) { Find $name 'Text' $MainWindow | Out-Null }
    Start-Sleep -Seconds 5
    Save-Picture 'Home'
    Write-Line "  it offers the new version from the disk: $(Test-Shown 'Restart now' 'Button' $MainWindow)"
  }
  Stop-Player
  Save-Data '4-opened'
  Step 'opening it lost nothing' { Compare-Data '3-new' '4-opened' }
  Step 'a changed setting and a film watched in the old version lose nothing else' {
    Start-Fresh
    $window = Open-Settings 'Audio'
    Press (Find-Id 'Vol50' $window)
    Start-Sleep -Seconds 1
    foreach ($page in 'Appearance', 'Shortcuts') { Select-Page $page $window; Save-Picture $page $window }
    Close-Window $window
    Stop-Player
    Watch $Two 2 | Out-Null
    Save-Data '4-used'
    Compare-Data '3-new' '4-used' @('history.json*', 'settings.json/playback/volume', 'posters*')
  }
}

Scenario '5-forward-again' {
  Step 'the old version updates once more' { Update-ByBanner 'new' }
  Stop-Player
  Save-Data '5-new'
  Step 'nothing is lost on the way back and forth' { Compare-Data '4-used' '5-new'; Write-Line "  the places: $(Get-Places)" }
  # The new version keeps the place of its queue in a file the old one does not know.
  Set-SilentVideo 'new'
  Step 'the film watched further in the old version is not set back' {
    $place = (Read-History)[$Two].Position
    Start-Fresh
    Start-Sleep -Seconds 4
    Save-Picture 'the start after it'
    if (Find-All "$($Films[1])*" 'Text' $MainWindow) { try { Write-Line "  it opened at $(Get-PlayingTime)" } catch { Write-Line '  it opened nothing by itself' } }
    Stop-Player
    $now = (Read-History)[$Two].Position
    Write-Line "  the place in History was $([Math]::Round($place, 1)), is $([Math]::Round($now, 1))"
    Save-Data '5-started'
    Assert ($now -ge $place - 1) "The place went back from $place to $now."
  }
}

# Both packages have to play without a picture by themselves: the film is open in the new version at once.
Scenario '6-queue' {
  if ($env:OKP_UI_CHECK_STAND_IN -ne '1') { Skip 'Up Next over an update' 'It needs packages that play without a picture.'; return }
  Step 'Restart now brings Up Next, the place and Repeat to the new version' {
    Stop-Player
    $setup = Start-Process $OldSetup '--silent' -PassThru -Wait
    Assert ($setup.ExitCode -eq 0) "Setup ended with $($setup.ExitCode)."
    $list = Join-Path $Media 'over-an-update.m3u'
    '#EXTM3U', $One, $Two, (Get-FilmPath $Films[3]) | Set-Content $list
    $shows = {
      $time = Get-PlayingTime
      Assert (Open-UpNext) 'There is no queue.'
      [Desk]::Move(200, 200); Start-Sleep -Milliseconds 700
      $all = [pscustomobject]@{ Time = $time; Rows = (Get-UpNext) -join ' / '; Repeat = Get-Mark 'RepeatButton' }
      Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 500
      $all
    }
    Set-Feed -WithNew
    Start-Fresh
    Set-Size $MainWindow 1280 800
    $was = $Player.Id
    Open-InPlayer @($list) $Films[0]
    Step-Forward 3
    [Desk]::SetForegroundWindow($MainWindow) | Out-Null
    Send-Key 'Space'
    Start-Sleep -Seconds 1
    $off = (& $shows).Repeat
    Assert (Open-UpNext) 'There is no queue.'
    Press (Find-Id 'RepeatButton' $MainWindow); Start-Sleep -Milliseconds 700
    Press (Find-Id 'ChaptersButton' $MainWindow); Start-Sleep -Milliseconds 500
    $before = & $shows
    Save-Picture 'Up Next before the restart'
    Write-Line "  before: $($before.Rows), at $($before.Time) s"
    Assert ((Get-Difference $off $before.Repeat) -gt 0) 'Repeat is not on.'
    Get-PlayingTime | Out-Null
    Press (Find 'Home' 'Button' $MainWindow)
    $button = Wait-For 'the button of the update' { Find-All '' 'Button' $MainWindow | Where-Object { $_.Current.AutomationId -eq 'UpdateRestartButton' } | Select-Object -First 1 } 240
    Write-Line "  the button says '$($button.Current.Name)'"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    try { Press $button } catch { Write-Line "  the answer to the press did not come: $($_.Exception.InnerException.Message)" }
    Wait-For 'the end of the old version' { -not (Get-Process -Id $was -ErrorAction Ignore) } 60 | Out-Null
    Write-Line "  the old version ended after $([Math]::Round($watch.Elapsed.TotalSeconds, 1)) s; on disk: $(@(Get-ChildItem $Data -Filter 'queue-resume*.json' | ForEach-Object Name) -join ', ')"
    Adopt-Player 'the player after the restart' 180 $was
    $is = (Get-Item $Installed).VersionInfo.ProductVersion
    Assert ($is -like "$NewVersion*") "It is $is and not $NewVersion."
    Set-Size $MainWindow 1280 800
    Start-Sleep -Seconds 3
    Save-Picture 'the new version'
    $after = & $shows
    Save-Picture 'Up Next after the restart'
    Write-Line "  after:  $($after.Rows), at $($after.Time) s, Repeat differs by $(Get-Difference $before.Repeat $after.Repeat)"
    Start-Sleep -Seconds 3
    $later = Get-PlayingTime
    Write-Line "  three seconds later it is at $later s"
    Assert ($later -eq $after.Time) 'It plays by itself.'
    Assert ($after.Rows -eq $before.Rows) 'The queue is another one.'
    Assert ([Math]::Abs($after.Time - $before.Time) -le 2) 'The place is another one.'
    Assert ((Get-Difference $before.Repeat $after.Repeat) -eq 0) 'Repeat is off.'
  }
}

# The sign-in is in clear text on disk only while yt-dlp runs with it. An update ends the player in the middle of that.
Scenario '7-youtube' {
  if ($env:OKP_UI_CHECK_STAND_IN -ne '1') { Skip 'a YouTube video over an update' 'It needs packages with a stand-in for YouTube.'; return }
  $server = [FakeServer]::new()
  $env:OKP_UI_CHECK_YOUTUBE = "http://127.0.0.1:$($server.Port)"
  try {
    Step 'Restart now ends the yt-dlp that has the sign-in and leaves no cookies' {
      Stop-Player
      $setup = Start-Process $OldSetup '--silent' -PassThru -Wait
      Assert ($setup.ExitCode -eq 0) "Setup ended with $($setup.ExitCode)."
      Set-Feed -WithNew
      Save-YouTubeSignIn
      Set-YouTubeAnswers $server
      Save-YtDlp $server.Port 12000 -SignInFor 'uicheck0001' # it needs 12 s to say that it wants the sign-in, and 12 s with it
      # Only the yt-dlp that came with the player gets the sign-in.
      $own = Get-ChildItem (Split-Path $Installed) -Recurse -Filter yt-dlp.exe | Select-Object -First 1
      Assert $own 'No yt-dlp came with the player.'
      foreach ($file in 'yt-dlp.exe', 'stand-in.txt') { Move-Item (Join-Path $LocalData "tools\$file") (Join-Path $own.DirectoryName $file) -Force }
      $signedIn = { @(Get-CimInstance Win32_Process -Filter "Name='yt-dlp.exe'" | Where-Object { $_.CommandLine -like '*--cookies*' }) }
      $cookies = { @(Get-ChildItem (Join-Path $LocalData 'youtube-cookies') -File -ErrorAction Ignore) }
      Start-Fresh
      Set-Size $MainWindow 1280 800
      $was = $Player.Id
      $window = Open-Other 'YouTube'
      $settings = Open-Settings 'About'
      $button = Wait-For 'the button of the update' { Find-All '' 'Button' $settings | Where-Object { $_.Current.AutomationId -eq 'RestartNowButton' -and $_.Current.IsEnabled } | Select-Object -First 1 } 240
      Write-Line "  the button says '$($button.Current.Name)'"
      $start = [Diagnostics.ProcessStartInfo]::new($App); $start.UseShellExecute = $false
      $start.ArgumentList.Add('https://www.youtube.com/watch?v=uicheck0001')
      Assert ([Diagnostics.Process]::Start($start).WaitForExit(20000)) 'The second start did not end.'
      Wait-For 'yt-dlp with the sign-in' { @(& $signedIn).Count -gt 0 } 40 | Out-Null
      Save-Picture 'the video is looked up' -Screen
      Assert (@(& $cookies).Count -eq 1) "There are $(@(& $cookies).Count) files of cookies."
      $watch = [Diagnostics.Stopwatch]::StartNew()
      try { Press $button } catch { Write-Line "  the answer to the press did not come: $($_.Exception.InnerException.Message)" }
      while ((Get-Process -Id $was -ErrorAction Ignore) -and $watch.Elapsed.TotalSeconds -lt 30) { Start-Sleep -Milliseconds 20 }
      # At once: the new version removes what it finds when it starts.
      $left = @(& $cookies); $text = ($left | ForEach-Object { "$($_.Length) bytes" }) -join ', '
      $runs = @(Get-Process yt-dlp -ErrorAction Ignore).Count
      Write-Line "  the old version ended after $([Math]::Round($watch.Elapsed.TotalSeconds, 1)) s; yt-dlp that run: $runs; files of cookies: $($left.Count) $text"
      Assert (-not (Get-Process -Id $was -ErrorAction Ignore)) 'The old version has not ended.'
      Adopt-Player 'the player after the restart' 180 $was
      $is = (Get-Item $Installed).VersionInfo.ProductVersion
      Assert ($is -like "$NewVersion*") "It is $is and not $NewVersion."
      Save-Picture 'the new version'
      Write-Line "  after the start of the new version: yt-dlp that run: $(@(Get-Process yt-dlp -ErrorAction Ignore).Count); files of cookies: $(@(& $cookies).Count)"
      Assert ($left.Count -eq 0) 'The cookies were left on disk.'
      Assert ($runs -eq 0) 'yt-dlp went on without the player.'
    }
  } finally { $server.Dispose(); $env:OKP_UI_CHECK_YOUTUBE = $null }
}

Copy-Item $served (Join-Path $Out 'served.txt') -ErrorAction Ignore
Stop-Process $FeedServer -Force -ErrorAction Ignore
$counts = $Journal | Group-Object Result -NoElement | ForEach-Object { "$($_.Count) $($_.Name)" }
Write-Line "Steps: $($counts -join ', ')"
ConvertTo-Json @($Journal) | Set-Content (Join-Path $Out 'journal.json')
if ($env:GITHUB_STEP_SUMMARY) {
  $rows = $Journal | ForEach-Object { "| $($_.Scenario) | $($_.Step) | $($_.Result) | $($_.Why -replace '\|', '/') | $($_.Picture) |" }
  @("Update from $OldVersion to $NewVersion, $Package package", '', '| Scenario | Step | Result | Why | Picture |', '|---|---|---|---|---|') + $rows | Add-Content $env:GITHUB_STEP_SUMMARY
}
if (-not $Journal.Count) { Write-Line "FAIL no scenario fits '$Scenarios'."; exit 1 }
if ($Journal | Where-Object Result -eq 'failed') { exit 1 }
exit 0 # else the code of the last program, which is not ours

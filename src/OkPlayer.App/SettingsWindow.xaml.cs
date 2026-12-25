using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using Microsoft.UI;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.Win32;
using OkPlayer.Core;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;
using Windows.UI;

namespace OkPlayer.App;

/// <summary>The Settings window — a left nav-rail + content pane over Mica (design band 9).</summary>
public sealed partial class SettingsWindow : Window
{
    private static readonly string[] PanelNames =
        { "Appearance", "Playback", "Subtitles", "Video", "Audio", "Shortcuts", "Integration", "Advanced", "About" };

    private bool _loaded;
    private bool _closed; // set in Closed; gate dispatcher-queued callbacks so they don't touch a dead window

    // Reads the live Windows personalization accent so the "System accent" card can preview the real colour.
    private readonly Windows.UI.ViewManagement.UISettings _ui = new();
    private Microsoft.UI.System.ThemeSettings? _themeSettings;

    /// <summary>Opens Settings on <paramref name="initialPanel"/> (by display name, e.g. "Subtitles"), or on
    /// About when null/unknown — About is the default landing page. The name argument is the deep-link seam:
    /// a caller that wants to jump straight to a specific panel passes its name.</summary>
    public SettingsWindow(string? initialPanel = null)
    {
        InitializeComponent();
        Title = "Settings";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        ResizeForDpi();
        ApplyTheme();
        App.Settings.Changed += ApplyTheme;
        App.Settings.Changed += OnSettingsChanged;
        App.MpvVersionChanged += OnMpvVersionChanged;
        App.Updates.Changed += OnUpdatesChanged; // a background check finishing while About is open refreshes the card
        InitYouTubeAccount();
        if (Content is FrameworkElement rootEl)
            rootEl.ActualThemeChanged += OnActualThemeChanged;
        Closed += (_, _) =>
        {
            _closed = true; // a Changed callback already queued must not touch the torn-down window's elements
            App.Settings.Changed -= ApplyTheme;
            App.Settings.Changed -= OnSettingsChanged;
            App.MpvVersionChanged -= OnMpvVersionChanged;
            App.Updates.Changed -= OnUpdatesChanged;
            KaraokeService.Close();
            _copyStatusTimer?.Stop(); // don't let a pending copy-status tick write to a torn-down element
            if (Content is FrameworkElement r)
                r.ActualThemeChanged -= OnActualThemeChanged;
        };
        MpvOptionsList.ItemsSource = MpvOptions; // the rows mutate in place; the collection notifies the list
        LoadAppearance();
        ShowVersion();
        _loaded = true;
        SelectPanel(initialPanel); // land on About by default (or the deep-linked panel)
    }

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    /// <summary>Size the window in LOGICAL pixels. The design's 760×560 is logical, but
    /// <see cref="Microsoft.UI.Windowing.AppWindow.Resize"/> takes physical pixels, so an unscaled call comes
    /// out cramped at >100% display scaling. Scale by the live window DPI; fall back to the raw 760×560 if the
    /// DPI can't be read.</summary>
    private void ResizeForDpi()
    {
        int width = 760, height = 560;
        try
        {
            IntPtr hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
            uint dpi = GetDpiForWindow(hwnd);
            if (dpi > 0)
            {
                double scale = dpi / 96.0;
                width = (int)Math.Round(760 * scale);
                height = (int)Math.Round(560 * scale);
            }
        }
        catch { /* DPI query failed — keep the safe unscaled logical size */ }
        AppWindow.Resize(new Windows.Graphics.SizeInt32(width, height));
    }

    /// <summary>Drive the rail selection (rather than just toggling visibility) so the chosen panel's
    /// load hook runs via <see cref="OnNavChanged"/>. Defaults to About; an unknown name also falls back to it.</summary>
    internal void SelectPanel(string? panelName)
    {
        int index = ResolvePanelIndex(panelName);
        if (index == 8)
            NavFooterList.SelectedIndex = 0; // About lives in the bottom-pinned footer list
        else
            NavList.SelectedIndex = index;
    }

    private static int ResolvePanelIndex(string? name)
    {
        if (!string.IsNullOrWhiteSpace(name))
        {
            int i = Array.FindIndex(PanelNames, p => string.Equals(p, name, StringComparison.OrdinalIgnoreCase));
            if (i >= 0)
                return i;
        }
        return 8; // About — the default landing panel
    }

    /// <summary>The Advanced editor rows — one per mpv.conf option. <see cref="LoadMpvConf"/> repopulates it
    /// from disk; the add/remove handlers mutate it; <see cref="OnMpvConfSave"/> serialises it back.</summary>
    public ObservableCollection<MpvOptionRow> MpvOptions { get; } = new();

    /// <summary>Fill the About spec sheet (a static snapshot). The rail has no version footer — the version
    /// lives in the About hero chip and the App card.</summary>
    private void ShowVersion()
    {
        PopulateAbout();
    }

    private const string Dash = "—"; // em dash: the honest "no value" placeholder for an unavailable fact

    /// <summary>Fill the About spec sheet from cheap, locally-available facts, read once as a static snapshot.
    /// The libmpv line can still be unknown here (it lands at engine attach), so it is also refreshed by
    /// <see cref="RefreshEngineVersion"/> on About-shown and on <see cref="App.MpvVersionChanged"/>. The
    /// stale-build tag fills in asynchronously (see <see cref="StartStaleCheck"/>).</summary>
    private void PopulateAbout()
    {
        string version = App.AppVersion;
        AboutHeroVersionChip.Text = string.IsNullOrEmpty(version) ? Dash : version;
        AboutAppVersion.Text = string.IsNullOrEmpty(version) ? Dash : version;

        // Release channel (currently "beta" for the whole pre-1.0 program): the hero chip (UPPER) + the App row.
        string channel = App.ReleaseChannel ?? "";
        AboutHeroChannelChip.Text = channel.ToUpperInvariant();
        AboutAppChannel.Text = channel.Length == 0 ? Dash : char.ToUpperInvariant(channel[0]) + channel[1..];

        // Built commit's short SHA. Empty outside a git build → an em dash with no state tag. A "-dirty" suffix
        // is kept verbatim (uncommitted build) and skips the stale check (see StartStaleCheck).
        string sha = App.GitSha;
        AboutBuildSha.Text = string.IsNullOrEmpty(sha) ? Dash : sha;

        // Hardware decode + the render path. hwdec reflects the persisted preference and is re-read on
        // About-shown (RefreshHwdec) because the Video panel can toggle it while this window is open — a
        // one-time snapshot would go stale. The graphics backend is the app's fixed render path.
        RefreshHwdec();
        AboutEngineGraphics.Text = GraphicsBackend;

        // Host facts.
        AboutHostWindows.Text = WindowsBuildString();
        AboutHostDotnet.Text = DotNetVersionString();
        AboutHostAppSdk.Text = WindowsAppSdkVersionString();
        AboutHostCpu.Text = RuntimeInformation.ProcessArchitecture.ToString().ToLowerInvariant();

        RefreshEngineVersion();
    }

    // The real render path: native desktop OpenGL shared into D3D11 via WGL_NV_DX_interop — no ANGLE (see
    // OkPlayer.Render). Single-sourced here so the Engine card and the copied diagnostics can't disagree.
    private const string GraphicsBackend = "OpenGL · WGL_NV_DX_interop → D3D11";

    /// <summary>Reflect the persisted hardware-decoding preference in the Engine card: on → method + accent
    /// "ON" tag, off → software with no tag. Re-read on About-shown (not just once at populate) because the
    /// Video panel can toggle the setting in the same window, which would otherwise leave a stale snapshot.</summary>
    private void RefreshHwdec()
    {
        if (AboutEngineHwdec is null)
            return; // the spec sheet isn't realised yet
        bool hw = App.Settings.Current.HardwareDecoding;
        AboutEngineHwdec.Text = HwdecMethod(hw);
        AboutHwdecTag.Visibility = hw ? Visibility.Visible : Visibility.Collapsed;
    }

    // The decode-method label paired with the on/off state, derived from the same bool — so the card and the
    // copied diagnostics can never disagree (the old "off · d3d11va" mismatch).
    private static string HwdecMethod(bool hardwareDecoding) => hardwareDecoding ? "d3d11va" : "software";

    // App.MpvVersion is captured off the UI thread at engine attach, which can land after this window is
    // already open and even already sitting on About. Marshal to this window and refresh the About engine
    // line so it surfaces immediately, instead of waiting for the user to leave and re-enter the panel.
    private void OnMpvVersionChanged() => DispatcherQueue?.TryEnqueue(RefreshEngineVersion);

    /// <summary>Show the libmpv engine version when known, else an em dash. The engine attaches — and the
    /// off-thread <c>mpv-version</c> read completes — only after media starts playing, so this is re-run when
    /// the About panel is shown and on <see cref="App.MpvVersionChanged"/>. The "mpv " prefix is stripped so
    /// the value cell shows just the number.</summary>
    private void RefreshEngineVersion()
    {
        if (AboutEngineMpv is null)
            return; // the spec sheet isn't realised yet (called before InitializeComponent completes)
        string? mpv = App.MpvVersion;
        AboutEngineMpv.Text = string.IsNullOrWhiteSpace(mpv) ? Dash : StripMpvPrefix(mpv);
    }

    private static string StripMpvPrefix(string s)
    {
        s = s.Trim();
        const string prefix = "mpv ";
        return s.StartsWith(prefix, StringComparison.OrdinalIgnoreCase) ? s[prefix.Length..].Trim() : s;
    }

    // ---- updates (About → Updates card) ----

    private bool _updatesReady; // suppress the Toggled that fires while we set the toggle's initial state in LoadUpdates

    /// <summary>Reflect the persisted auto-check preference and the live update state in the About → Updates card.
    /// Called when the About panel is shown.</summary>
    private void LoadUpdates()
    {
        if (AutoUpdateToggle is null)
            return;
        _updatesReady = false;
        AutoUpdateToggle.IsOn = App.Settings.Current.AutoCheckUpdates;
        _updatesReady = true;
        RefreshUpdatesUi();
    }

    /// <summary>Render the update card from the lifecycle's projection: the status line, which control is
    /// offered, what it is called and whether it can be pressed all come out of
    /// <see cref="OkPlayer.Core.UpdateLifecycle.Describe"/> (issue #682). Nothing here composes update text —
    /// that is what let the card claim "up to date" while an applied update waited for a restart (#660), and
    /// what made a dev build a hand-written special case. Safe to call repeatedly and from the
    /// <see cref="OnUpdatesChanged"/> handler.</summary>
    private void RefreshUpdatesUi()
    {
        if (AboutUpdateStatus is null)
            return; // the card isn't realised yet
        UpdatePresentation update = App.Updates.Presentation;
        AboutUpdateStatus.Text = update.UpdatesMessage;

        // Two controls, split by what the action does: the plain button runs a check, the accent one acts on
        // a discovered update (and, when it closes the app to do it, says so on its face).
        UpdateAction? action = update.Action;
        bool checkAction = action is UpdateAction.CheckNow or UpdateAction.Retry;
        bool updateAction = action is UpdateAction.DownloadUpdate
            or UpdateAction.ApplyAndRestart
            or UpdateAction.RestartToFinish;
        CheckUpdatesButton.Visibility = checkAction ? Visibility.Visible : Visibility.Collapsed;
        CheckUpdatesButton.IsEnabled = update.ActionsEnabled;
        RestartNowButton.Visibility = updateAction ? Visibility.Visible : Visibility.Collapsed;
        RestartNowButton.IsEnabled = update.ActionsEnabled;
        if (action is { } offered)
        {
            string label = OkPlayer.Core.UpdateLifecycle.Label(offered);
            if (checkAction)
                CheckUpdatesButton.Content = label;
            else if (updateAction)
                RestartNowButton.Content = label;
        }
    }

    // UpdateService.Changed can fire off the UI thread (the background check completes on a worker) — marshal first,
    // and gate on _closed so a callback queued just as the window closes can't write to torn-down elements.
    private void OnUpdatesChanged() => DispatcherQueue?.TryEnqueue(() => { if (!_closed) RefreshUpdatesUi(); });

    // Both buttons take whatever action the projection is currently offering — the label the user pressed and
    // the action taken cannot drift apart, and a state that offers nothing does nothing.
    private void OnCheckForUpdates(object sender, RoutedEventArgs e) => InvokeOfferedAction();

    private void OnRestartNow(object sender, RoutedEventArgs e) => InvokeOfferedAction();

    private void InvokeOfferedAction()
    {
        UpdatePresentation update = App.Updates.Presentation;
        if (!update.ActionsEnabled || update.Action is not { } action)
            return;
        App.Updates.Invoke(action);
        RefreshUpdatesUi(); // the Changed event drives later refreshes; reflect the new state immediately
    }

    private void OnAutoUpdateToggled(object sender, RoutedEventArgs e)
    {
        if (!_updatesReady)
            return; // ignore the programmatic IsOn set in LoadUpdates
        App.Settings.Current.AutoCheckUpdates = AutoUpdateToggle.IsOn;
        App.Settings.Save();
    }

    /// <summary>The Windows build, with the UBR revision appended when the registry exposes it
    /// (e.g. "26100.1742"); degrades to the bare build number if the value can't be read.</summary>
    private static string WindowsBuildString()
    {
        int build = Environment.OSVersion.Version.Build;
        try
        {
            using var key = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
            if (key?.GetValue("UBR") is int ubr)
                return $"{build}.{ubr}";
        }
        catch { /* registry read blocked — fall back to the bare build number */ }
        return build.ToString();
    }

    /// <summary>The running .NET runtime version, e.g. ".NET 9.0.6" → "9.0.6"; the raw description otherwise.</summary>
    private static string DotNetVersionString()
    {
        string d = RuntimeInformation.FrameworkDescription.Trim();
        const string prefix = ".NET ";
        return d.StartsWith(prefix, StringComparison.Ordinal) ? d[prefix.Length..].Trim() : d;
    }

    /// <summary>The Windows App SDK / WinUI 3 version, read from the loaded Microsoft.WinUI assembly (file
    /// version preferred, assembly version as a fallback). An em dash if neither is readable.</summary>
    private static string WindowsAppSdkVersionString()
    {
        try
        {
            System.Reflection.Assembly asm = typeof(Microsoft.UI.Xaml.Application).Assembly;
            string location = asm.Location;
            if (!string.IsNullOrEmpty(location))
            {
                string? fileVersion = System.Diagnostics.FileVersionInfo.GetVersionInfo(location).FileVersion;
                if (!string.IsNullOrWhiteSpace(fileVersion))
                    return fileVersion.Trim();
            }
            Version? v = asm.GetName().Version;
            if (v is not null && v != new Version(0, 0, 0, 0))
                return v.ToString();
        }
        catch { /* unreadable assembly metadata — fall back to the em dash */ }
        return Dash;
    }

    // ── About: diagnostics copy ────────────────────────────────────────

    private void OnCopyDiagnostics(object sender, RoutedEventArgs e)
    {
        try
        {
            var data = new DataPackage { RequestedOperation = DataPackageOperation.Copy };
            data.SetText(BuildDiagnosticsText());
            Clipboard.SetContent(data);
            ShowCopyStatus("Diagnostics copied");
        }
        catch
        {
            ShowCopyStatus("Couldn't copy");
        }
    }

    /// <summary>The whole sheet as plain text (the README diagnostics format), built from the same live
    /// values shown in the cards.</summary>
    private string BuildDiagnosticsText()
    {
        string buildLine = $"Build {AboutBuildSha.Text}";

        bool hw = App.Settings.Current.HardwareDecoding;
        string hwLine = $"{(hw ? "on" : "off")} · {HwdecMethod(hw)}"; // both from the live bool — never "off · d3d11va"

        var sb = new System.Text.StringBuilder();
        // The About surface's own sentence, from the update lifecycle: version plus what is true about it
        // right now — so a pasted diagnostic cannot claim a build the app is not running (#660).
        sb.Append(App.Updates.Presentation.AboutMessage).Append('\n');
        sb.Append(buildLine).Append('\n');
        sb.Append("License GPL-3.0-or-later\n\n");
        sb.Append("Engine\n");
        AppendDiagLine(sb, "libmpv", AboutEngineMpv.Text);
        AppendDiagLine(sb, "FFmpeg", Dash);
        AppendDiagLine(sb, "Render API", "libmpv render");
        AppendDiagLine(sb, "Graphics", GraphicsBackend);
        AppendDiagLine(sb, "Hardware decode", hwLine);
        sb.Append("\nHost\n");
        AppendDiagLine(sb, "Windows 11", AboutHostWindows.Text);
        AppendDiagLine(sb, ".NET", AboutHostDotnet.Text);
        AppendDiagLine(sb, "Windows App SDK", AboutHostAppSdk.Text);
        AppendDiagLine(sb, "CPU", AboutHostCpu.Text);
        AppendDiagLine(sb, "GPU", Dash);
        return sb.ToString();
    }

    private static void AppendDiagLine(System.Text.StringBuilder sb, string label, string value)
        => sb.Append("  ").Append(label.PadRight(17)).Append(value).Append('\n');

    private Microsoft.UI.Xaml.DispatcherTimer? _copyStatusTimer;

    private void ShowCopyStatus(string text)
    {
        AboutCopyStatus.Text = text;
        _copyStatusTimer ??= CreateCopyStatusTimer();
        _copyStatusTimer.Stop();
        _copyStatusTimer.Start();
    }

    private Microsoft.UI.Xaml.DispatcherTimer CreateCopyStatusTimer()
    {
        var t = new Microsoft.UI.Xaml.DispatcherTimer { Interval = TimeSpan.FromSeconds(2) };
        t.Tick += (_, _) => { t.Stop(); AboutCopyStatus.Text = string.Empty; };
        return t;
    }

    private void ApplyTheme() => AccentManager.ApplyTo(this);

    // ── The settings file is not read: in use, or of a newer player ────

    private void ShowUnreadNotice()
    {
        SettingsNotice? notice = App.Settings.UnreadNotice(shortcuts: ShortcutsPanel.Visibility == Visibility.Visible);
        if (notice is not null)
        {
            UnreadNotice.Message = notice.Text;
            ReadSettingsAgain.Visibility = notice.CanTryAgain ? Visibility.Visible : Visibility.Collapsed;
        }
        UnreadNotice.IsOpen = notice is not null;
        UnreadNotice.Visibility = notice is not null ? Visibility.Visible : Visibility.Collapsed; // or its margin stays
    }

    private void OnReadSettingsAgain(object sender, RoutedEventArgs e)
    {
        App.Settings.TryRead(); // raises Changed when it worked
        ShowUnreadNotice();     // or the reason is another one now
    }

    private void OnSettingsChanged()
    {
        bool wasUnread = UnreadNotice.IsOpen;
        ShowUnreadNotice();
        if (wasUnread && !UnreadNotice.IsOpen)
            ShowValuesAgain();
    }

    /// <summary>The page was filled with defaults, and the viewer's own settings are known now. What is typed into
    /// fields that are not from the settings file stays.</summary>
    private void ShowValuesAgain()
    {
        if (AppearancePanel.Visibility == Visibility.Visible)
            LoadAppearance();
        else if (PlaybackPanel.Visibility == Visibility.Visible)
            LoadPlayback();
        else if (SubtitlesPanel.Visibility == Visibility.Visible)
            LoadSubtitles();
        else if (VideoPanel.Visibility == Visibility.Visible)
            LoadVideo();
        else if (AudioPanel.Visibility == Visibility.Visible)
            LoadAudio();
        else if (ShortcutsPanel.Visibility == Visibility.Visible)
            LoadShortcuts();
        else if (IntegrationPanel.Visibility == Visibility.Visible)
            LoadRetention();
        else if (AboutPanel.Visibility == Visibility.Visible)
        {
            RefreshHwdec();
            LoadUpdates();
        }
    }

    // The segment pills and shortcut editor rows bake theme-dependent colors when they are built.
    // ActualThemeChanged fires whenever the effective theme flips — by setting change or
    // a system light/dark switch while on Auto — and the new theme is already in effect, so rebuild the
    // chips and re-style the visible panel here so their contrast tracks the theme.
    private void OnActualThemeChanged(FrameworkElement sender, object args)
    {
        if (!_loaded)
            return;
        // Re-style only the theme-dependent visuals — never reload panel data (reloading Advanced would
        // discard unsaved mpv.conf edits). The key chips bake the theme when built, so drop them and let
        // them rebuild (now if visible, else on next show); the selected segment pill is re-styled in place.
        _shortcutsBuilt = false;
        _capturingShortcutRow = null;
        _shortcutRows.Clear();
        ShortcutsHost.Children.Clear();
        if (AppearancePanel.Visibility == Visibility.Visible)
            RefreshAppearance(); // the theme/accent pills are themed too — and this panel hosts the switch
        else if (ShortcutsPanel.Visibility == Visibility.Visible)
            LoadShortcuts();
        else if (PlaybackPanel.Visibility == Visibility.Visible)
            RefreshPlayback();
        else if (SubtitlesPanel.Visibility == Visibility.Visible)
            LoadSubtitles();
        else if (VideoPanel.Visibility == Visibility.Visible)
            LoadVideo();
        else if (AudioPanel.Visibility == Visibility.Visible)
            LoadAudio();
    }

    private bool _navSyncing; // guards the cross-list deselect from re-entering this handler

    // The rail is split: the main list holds Appearance..Advanced, and About is a bottom-pinned one-item
    // footer list. Selecting in one clears the other so only one row is ever highlighted. Index 8 == About.
    private void OnNavChanged(object sender, SelectionChangedEventArgs e)
    {
        if (AppearancePanel is null) // SelectedIndex=0 fires during InitializeComponent, before the pane exists
            return;
        if (_navSyncing)
            return; // a deselection we just triggered on the other list — ignore it
        int i;
        if (ReferenceEquals(sender, NavFooterList))
        {
            if (NavFooterList.SelectedIndex < 0)
                return;
            i = 8; // About
            _navSyncing = true; NavList.SelectedIndex = -1; _navSyncing = false;
        }
        else
        {
            if (NavList.SelectedIndex < 0)
                return;
            i = NavList.SelectedIndex;
            _navSyncing = true; NavFooterList.SelectedIndex = -1; _navSyncing = false;
        }
        ShowPanel(i);
    }

    private void ShowPanel(int i)
    {
        bool appearance = i == 0;
        bool playback = i == 1;
        bool subtitles = i == 2;
        bool video = i == 3;
        bool audio = i == 4;
        bool shortcuts = i == 5;
        bool integration = i == 6;
        bool advanced = i == 7;
        bool about = i == 8;
        App.Settings.TryRead(); // another look at a file that was in use
        AppearancePanel.Visibility = appearance ? Visibility.Visible : Visibility.Collapsed;
        PlaybackPanel.Visibility = playback ? Visibility.Visible : Visibility.Collapsed;
        SubtitlesPanel.Visibility = subtitles ? Visibility.Visible : Visibility.Collapsed;
        VideoPanel.Visibility = video ? Visibility.Visible : Visibility.Collapsed;
        AudioPanel.Visibility = audio ? Visibility.Visible : Visibility.Collapsed;
        ShortcutsPanel.Visibility = shortcuts ? Visibility.Visible : Visibility.Collapsed;
        IntegrationPanel.Visibility = integration ? Visibility.Visible : Visibility.Collapsed;
        AdvancedPanel.Visibility = advanced ? Visibility.Visible : Visibility.Collapsed;
        AboutPanel.Visibility = about ? Visibility.Visible : Visibility.Collapsed;
        ShowUnreadNotice();
        Pages.ChangeView(null, 0, null, disableAnimation: true); // a page starts at its top, where the notice is
        if (advanced)
        {
            LoadMpvConf();
        }
        else if (about)
        {
            RefreshHwdec();         // the Video panel can toggle hwdec while this window is open — re-read it
            RefreshEngineVersion(); // engine version may have been captured after this window opened
            LoadUpdates();          // reflect the persisted auto-check pref + the live update state
        }
        else if (appearance)
            LoadAppearance();
        else if (integration)
            LoadIntegration();
        else if (playback)
            LoadPlayback();
        else if (subtitles)
            LoadSubtitles();
        else if (video)
            LoadVideo();
        else if (audio)
            LoadAudio();
        else if (shortcuts)
            LoadShortcuts();
    }

    // ── Shortcuts panel (interactive shared-model editor) ──────────────

    private sealed class ShortcutEditorRow
    {
        public required OkPlayer.Core.ShortcutAction Action { get; init; }
        public required OkPlayer.Core.ShortcutChord DefaultChord { get; init; }
        public required OkPlayer.Core.ShortcutChord Primary { get; set; }
        public OkPlayer.Core.ShortcutChord? Secondary { get; set; }
        public required Border Container { get; init; }
        public required Button PrimaryButton { get; init; }
        public required TextBlock PrimaryLabel { get; init; }
        public required Button SecondaryButton { get; init; }
        public required TextBlock SecondaryLabel { get; init; }
        public required TextBlock Badge { get; init; }
        public required Button ResetButton { get; init; }
    }

    private readonly List<ShortcutEditorRow> _shortcutRows = new();
    private bool _shortcutsBuilt;
    private ShortcutEditorRow? _capturingShortcutRow;
    private OkPlayer.Core.ShortcutSlot _capturingShortcutSlot;

    private string _shownKeybindings = ""; // what the rows were made from
    private bool _shortcutsUnread;         // the rows show defaults, because the viewer's own shortcuts are not known

    private void LoadShortcuts()
    {
        bool read = App.Settings.UnreadNotice(shortcuts: true) is null;
        if (_shortcutsBuilt && read && !_shortcutsUnread && _shownKeybindings == App.Settings.Current.Keybindings)
            return;

        _capturingShortcutRow = null;
        _shortcutRows.Clear();
        ShortcutsHost.Children.Clear();
        _shownKeybindings = App.Settings.Current.Keybindings;
        _shortcutsUnread = !read;
        IReadOnlyList<OkPlayer.Core.ShortcutBinding> bindings;
        try
        {
            bindings = OkPlayer.Core.ShortcutModel.ResolvedBindingsFromText(
                App.Settings.Current.Keybindings,
                WindowsShortcutKeys.Instance);
            SetShortcutStatus("Ready");
        }
        catch (OkPlayer.Core.ShortcutConfigException error)
        {
            bindings = OkPlayer.Core.ShortcutModel.DefaultBindings();
            SetShortcutStatus($"Saved shortcuts were invalid; defaults shown ({error.Message})", error: true);
        }

        foreach (OkPlayer.Core.ShortcutAction action in OkPlayer.Core.ShortcutModel.Actions)
        {
            var chords = OkPlayer.Core.ShortcutModel.ChordsForAction(bindings, action);
            ShortcutEditorRow row = BuildShortcutEditorRow(action, chords[0], chords.Count > 1 ? chords[1] : null);
            _shortcutRows.Add(row);
            ShortcutsHost.Children.Add(row.Container);
        }
        _shortcutsBuilt = true;
        RefreshAllShortcutRows();
        FilterShortcutRows();
        if (_shortcutsUnread)
            foreach (ShortcutEditorRow row in _shortcutRows)
            {
                row.PrimaryButton.IsEnabled = row.SecondaryButton.IsEnabled = false;
                // Without colours of their own the labels take the one of a disabled button.
                row.PrimaryLabel.ClearValue(TextBlock.ForegroundProperty);
                row.SecondaryLabel.ClearValue(TextBlock.ForegroundProperty);
                row.SecondaryButton.BorderBrush = row.PrimaryButton.BorderBrush;
            }
    }

    private ShortcutEditorRow BuildShortcutEditorRow(
        OkPlayer.Core.ShortcutAction action,
        OkPlayer.Core.ShortcutChord primary,
        OkPlayer.Core.ShortcutChord? secondary)
    {
        var container = new Border
        {
            BorderBrush = Res("OkCardStrokeBrush", new SolidColorBrush(Color.FromArgb(0x12, 0, 0, 0))),
            BorderThickness = new Thickness(0, 0, 0, 1),
            Padding = new Thickness(0, 8, 0, 8),
        };
        var grid = new Grid { ColumnSpacing = 8 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var text = new StackPanel { Spacing = 1, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 8, 0) };
        text.Children.Add(new TextBlock
        {
            Text = action.Label(),
            FontSize = 12.5,
            Foreground = Res("OkTextPrimaryBrush", new SolidColorBrush(Colors.Black)),
        });
        text.Children.Add(new TextBlock
        {
            Text = action.Id(),
            FontSize = 10.5,
            FontFamily = new FontFamily("Cascadia Code, Consolas"),
            Foreground = Res("OkTextFaintBrush", new SolidColorBrush(Color.FromArgb(0x66, 0, 0, 0))),
        });
        grid.Children.Add(text);

        var badge = new TextBlock
        {
            Text = "CUSTOM",
            FontSize = 9.5,
            FontWeight = FontWeights.SemiBold,
            CharacterSpacing = 45,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = Res("OkAccentTextBrush", AccentText),
            Visibility = Visibility.Collapsed,
        };
        Grid.SetColumn(badge, 1);
        grid.Children.Add(badge);

        var primaryLabel = ShortcutButtonLabel(primary.Label);
        var primaryButton = ShortcutButton(primaryLabel, 104);
        Grid.SetColumn(primaryButton, 2);
        grid.Children.Add(primaryButton);

        var secondaryLabel = ShortcutButtonLabel(secondary?.Label ?? "Add");
        var secondaryButton = ShortcutButton(secondaryLabel, 88);
        Grid.SetColumn(secondaryButton, 3);
        grid.Children.Add(secondaryButton);

        var reset = new Button
        {
            Content = "Reset",
            Background = new SolidColorBrush(Colors.Transparent),
            BorderThickness = new Thickness(0),
            Padding = new Thickness(7, 5, 7, 5),
            FontSize = 11.5,
            Foreground = Res("OkAccentTextBrush", AccentText),
            VerticalAlignment = VerticalAlignment.Center,
        };
        Grid.SetColumn(reset, 4);
        grid.Children.Add(reset);
        container.Child = grid;

        var row = new ShortcutEditorRow
        {
            Action = action,
            DefaultChord = OkPlayer.Core.ShortcutModel.DefaultChord(action),
            Primary = primary,
            Secondary = secondary,
            Container = container,
            PrimaryButton = primaryButton,
            PrimaryLabel = primaryLabel,
            SecondaryButton = secondaryButton,
            SecondaryLabel = secondaryLabel,
            Badge = badge,
            ResetButton = reset,
        };

        primaryButton.Click += (_, _) => BeginShortcutCapture(row, OkPlayer.Core.ShortcutSlot.Primary);
        secondaryButton.Click += (_, _) => BeginShortcutCapture(row, OkPlayer.Core.ShortcutSlot.Secondary);
        primaryButton.KeyDown += (_, e) => OnShortcutCaptureKeyDown(row, OkPlayer.Core.ShortcutSlot.Primary, e);
        secondaryButton.KeyDown += (_, e) => OnShortcutCaptureKeyDown(row, OkPlayer.Core.ShortcutSlot.Secondary, e);
        reset.Click += (_, _) => ResetShortcutRow(row);
        return row;
    }

    private TextBlock ShortcutButtonLabel(string text) => new()
    {
        Text = text,
        FontFamily = new FontFamily("Cascadia Code, Consolas"),
        FontSize = 11.5,
        FontWeight = FontWeights.SemiBold,
        HorizontalAlignment = HorizontalAlignment.Center,
        Foreground = Res("OkTextPrimaryBrush", new SolidColorBrush(Colors.Black)),
    };

    private Button ShortcutButton(TextBlock label, double minWidth) => new()
    {
        Content = label,
        MinWidth = minWidth,
        Height = 36,
        Padding = new Thickness(10, 4, 10, 4),
        CornerRadius = new CornerRadius(7),
        UseSystemFocusVisuals = true,
    };

    private void BeginShortcutCapture(ShortcutEditorRow row, OkPlayer.Core.ShortcutSlot slot)
    {
        ClearShortcutConflicts();
        _capturingShortcutRow = row;
        _capturingShortcutSlot = slot;
        RefreshAllShortcutRows();
        Button button = slot == OkPlayer.Core.ShortcutSlot.Primary ? row.PrimaryButton : row.SecondaryButton;
        TextBlock label = slot == OkPlayer.Core.ShortcutSlot.Primary ? row.PrimaryLabel : row.SecondaryLabel;
        label.Text = "Press keys";
        button.BorderBrush = Res("OkAccentBrush", Accent);
        button.BorderThickness = new Thickness(2);
        SetShortcutStatus($"Recording {row.Action.Label()}");
        button.Focus(FocusState.Keyboard);
    }

    private void OnShortcutCaptureKeyDown(
        ShortcutEditorRow row,
        OkPlayer.Core.ShortcutSlot slot,
        KeyRoutedEventArgs e)
    {
        if (_capturingShortcutRow != row || _capturingShortcutSlot != slot)
            return;
        e.Handled = true;

        if (WindowsShortcutKeys.IsSystemMediaKey(e.Key))
        {
            SetShortcutStatus("Media keys are managed by system media controls.", error: true);
            return;
        }

        string? keyName = WindowsShortcutKeys.CanonicalName(e.Key);
        if (!OkPlayer.Core.ShortcutModel.TryChordFromCapturedKey(
                keyName,
                WindowsShortcutKeys.CurrentModifiers(),
                out OkPlayer.Core.ShortcutChord? chord,
                out string? message))
        {
            SetShortcutStatus(message ?? "This key cannot be assigned.", error: true);
            return;
        }

        OkPlayer.Core.ShortcutAction? conflict = OkPlayer.Core.ShortcutModel.SlotConflict(
            ShortcutActionRows(), row.Action, slot, chord!);
        if (conflict is not null)
        {
            MarkShortcutConflict(row.Action, conflict.Value);
            SetShortcutStatus($"{conflict.Value.Label()} already uses {chord!.Label}.", error: true);
            return;
        }

        if (slot == OkPlayer.Core.ShortcutSlot.Primary)
            row.Primary = chord!;
        else
            row.Secondary = chord!;
        _capturingShortcutRow = null;
        ClearShortcutConflicts();
        RefreshAllShortcutRows();
        SaveShortcutRows("Shortcut saved");
    }

    private IEnumerable<OkPlayer.Core.ActionChords> ShortcutActionRows()
        => _shortcutRows.Select(row => new OkPlayer.Core.ActionChords(row.Action, row.Primary, row.Secondary));

    private void RefreshAllShortcutRows()
    {
        foreach (ShortcutEditorRow row in _shortcutRows)
            RefreshShortcutRow(row);
        ResetAllShortcutsButton.IsEnabled = _shortcutRows.Any(IsCustomShortcutRow);
    }

    private void RefreshShortcutRow(ShortcutEditorRow row)
    {
        bool isCustom = IsCustomShortcutRow(row);
        row.PrimaryLabel.Text = row.Primary.Label;
        row.SecondaryLabel.Text = row.Secondary?.Label ?? "Add";
        row.Badge.Visibility = isCustom ? Visibility.Visible : Visibility.Collapsed;
        row.ResetButton.IsEnabled = isCustom;

        Brush fill = Res("OkSubtleFillBrush", new SolidColorBrush(Color.FromArgb(0x0D, 0, 0, 0)));
        Brush stroke = Res("OkStrokeBrush", new SolidColorBrush(Color.FromArgb(0x14, 0, 0, 0)));
        Brush accent = Res("OkAccentBrush", Accent);
        row.PrimaryButton.Background = fill;
        row.PrimaryButton.BorderBrush = stroke;
        row.PrimaryButton.BorderThickness = new Thickness(1);
        row.SecondaryButton.Background = new SolidColorBrush(Colors.Transparent);
        row.SecondaryButton.BorderBrush = accent;
        row.SecondaryButton.BorderThickness = new Thickness(1);
        row.SecondaryLabel.Foreground = row.Secondary is null
            ? Res("OkAccentTextBrush", accent)
            : Res("OkTextPrimaryBrush", new SolidColorBrush(Colors.Black));
    }

    private static bool IsCustomShortcutRow(ShortcutEditorRow row)
        => row.Primary != row.DefaultChord || row.Secondary is not null;

    private void ResetShortcutRow(ShortcutEditorRow row)
    {
        _capturingShortcutRow = null;
        ClearShortcutConflicts();
        row.Primary = row.DefaultChord;
        row.Secondary = null;
        RefreshAllShortcutRows();
        SaveShortcutRows("Shortcut reset");
    }

    private void OnResetAllShortcuts(object sender, RoutedEventArgs e)
    {
        _capturingShortcutRow = null;
        ClearShortcutConflicts();
        foreach (ShortcutEditorRow row in _shortcutRows)
        {
            row.Primary = row.DefaultChord;
            row.Secondary = null;
        }
        RefreshAllShortcutRows();
        SaveShortcutRows("All shortcuts reset");
    }

    private void SaveShortcutRows(string successMessage)
    {
        var bindings = OkPlayer.Core.ShortcutModel.BindingsFromActionChords(ShortcutActionRows());
        try
        {
            OkPlayer.Core.ShortcutModel.ValidateConflicts(bindings);
        }
        catch (OkPlayer.Core.ShortcutConfigException error)
        {
            SetShortcutStatus(error.Message, error: true);
            return;
        }
        string edited = OkPlayer.Core.ShortcutModel.ConfigTextFromBindings(bindings);
        switch (App.Settings.SaveKeybindings(_shownKeybindings, edited))
        {
            case ShortcutSave.Saved:
                _shownKeybindings = edited;
                SetShortcutStatus(successMessage);
                break;
            case ShortcutSave.NotWritten:
                _shownKeybindings = edited;
                SetShortcutStatus("The shortcuts could not be saved. They hold until the player closes.", error: true);
                break;
            case ShortcutSave.Unread:
                LoadShortcuts(); // takes the change back
                ShowUnreadNotice();
                break;
            case ShortcutSave.Outdated:
                LoadShortcuts();
                SetShortcutStatus("Your saved shortcuts could be read only now. Make the change again.", error: true);
                break;
        }
    }

    private void ClearShortcutConflicts()
    {
        Brush divider = Res("OkCardStrokeBrush", new SolidColorBrush(Color.FromArgb(0x12, 0, 0, 0)));
        foreach (ShortcutEditorRow row in _shortcutRows)
        {
            row.Container.Background = new SolidColorBrush(Colors.Transparent);
            row.Container.BorderBrush = divider;
            row.Container.BorderThickness = new Thickness(0, 0, 0, 1);
            row.Container.CornerRadius = new CornerRadius(0);
            RefreshShortcutRow(row);
        }
    }

    private void MarkShortcutConflict(OkPlayer.Core.ShortcutAction left, OkPlayer.Core.ShortcutAction right)
    {
        ClearShortcutConflicts();
        Brush error = Res("OkErrorBrush", new SolidColorBrush(Color.FromArgb(0xFF, 0xB4, 0x23, 0x18)));
        Brush tint = new SolidColorBrush(IsDark
            ? Color.FromArgb(0x18, 0xFF, 0x6B, 0x5E)
            : Color.FromArgb(0x0F, 0xB4, 0x23, 0x18));
        foreach (ShortcutEditorRow row in _shortcutRows.Where(row => row.Action == left || row.Action == right))
        {
            row.Container.Background = tint;
            row.Container.BorderBrush = error;
            row.Container.BorderThickness = new Thickness(1);
            row.Container.CornerRadius = new CornerRadius(7);
            row.PrimaryButton.BorderBrush = error;
            row.SecondaryButton.BorderBrush = error;
        }
        if (_capturingShortcutRow is { } capturing)
        {
            TextBlock label = _capturingShortcutSlot == ShortcutSlot.Primary
                ? capturing.PrimaryLabel
                : capturing.SecondaryLabel;
            label.Text = "Press keys";
        }
    }

    private void SetShortcutStatus(string text, bool error = false)
    {
        ShortcutStatus.Text = text;
        ShortcutStatus.Foreground = error
            ? Res("OkErrorBrush", new SolidColorBrush(Color.FromArgb(0xFF, 0xB4, 0x23, 0x18)))
            : Res("OkTextSecondaryBrush", new SolidColorBrush(Color.FromArgb(0x99, 0, 0, 0)));
    }

    private void OnShortcutSearchChanged(object sender, TextChangedEventArgs e) => FilterShortcutRows();

    private void FilterShortcutRows()
    {
        if (!_shortcutsBuilt)
            return;
        string query = ShortcutSearch.Text.Trim();
        foreach (ShortcutEditorRow row in _shortcutRows)
        {
            bool visible = query.Length == 0
                || row.Action.Label().Contains(query, StringComparison.OrdinalIgnoreCase)
                || row.Action.Id().Contains(query, StringComparison.OrdinalIgnoreCase)
                || row.Primary.Label.Contains(query, StringComparison.OrdinalIgnoreCase)
                || (row.Secondary?.Label.Contains(query, StringComparison.OrdinalIgnoreCase) ?? false);
            row.Container.Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
        }
    }

    // ── Subtitles panel ────────────────────────────────────────────────

    private void LoadSubtitles()
    {
        var s = App.Settings.Current;
        StyleSegment(SubSmall, Math.Abs(s.SubtitleScale - 0.8) < 0.001);
        StyleSegment(SubNormal, Math.Abs(s.SubtitleScale - 1.0) < 0.001);
        StyleSegment(SubLarge, Math.Abs(s.SubtitleScale - 1.4) < 0.001);
        StyleSegment(SubBottom, s.SubtitlePosition == 100);
        StyleSegment(SubRaised, s.SubtitlePosition == 90);
        string style = OkPlayer.Core.SubtitleStyle.FromKey(s.SubtitleStyle).Key;
        StyleSegment(SubStyleDefault, style == "Default");
        StyleSegment(SubStyleBold, style == "Bold");
        StyleSegment(SubStyleClassic, style == "Classic");
        StyleSegment(SubStyleContrast, style == "Contrast");
    }

    private void OnSubSize(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string t } &&
            double.TryParse(t, System.Globalization.NumberStyles.Any, System.Globalization.CultureInfo.InvariantCulture, out double v))
        {
            App.Settings.Current.SubtitleScale = v;
            App.Settings.Save();
            LoadSubtitles();
        }
    }

    private void OnSubPos(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string t } && int.TryParse(t, out int v))
        {
            App.Settings.Current.SubtitlePosition = v;
            App.Settings.Save();
            LoadSubtitles();
        }
    }

    private void OnSubStyle(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string key })
        {
            // Normalize through FromKey so only a known preset key is ever persisted (an unknown Tag, or a
            // hand-edited settings value, collapses to Default rather than sticking an invalid key).
            App.Settings.Current.SubtitleStyle = OkPlayer.Core.SubtitleStyle.FromKey(key).Key;
            App.Settings.Save();
            LoadSubtitles();
        }
    }

    // ── Video / Audio panels ───────────────────────────────────────────

    private bool _videoReady; // suppress ValueChanged while reflecting persisted slider values

    private void LoadVideo()
    {
        _videoReady = false;
        bool hw = App.Settings.Current.HardwareDecoding;
        StyleSegment(Hwdec1, hw);
        StyleSegment(Hwdec0, !hw);
        LoadVideoAdjustment(VideoAdjustmentKind.Brightness, BrightnessSlider, BrightnessValue);
        LoadVideoAdjustment(VideoAdjustmentKind.Contrast, ContrastSlider, ContrastValue);
        LoadVideoAdjustment(VideoAdjustmentKind.Saturation, SaturationSlider, SaturationValue);
        LoadVideoAdjustment(VideoAdjustmentKind.Gamma, GammaSlider, GammaValue);
        _videoReady = true;
    }

    private void OnHwdec(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string t })
        {
            App.Settings.Current.HardwareDecoding = t == "1";
            App.Settings.Save();
            LoadVideo();
        }
    }

    private static string FormatVideoAdjustment(double value)
        => value > 0 ? $"+{value:0}" : $"{value:0}";

    private static void LoadVideoAdjustment(VideoAdjustmentKind kind, Slider slider, TextBlock valueLabel)
    {
        double value = App.Settings.Current.VideoAdjustment(kind);
        slider.Value = value;
        valueLabel.Text = FormatVideoAdjustment(value);
    }

    private void ChangeVideoAdjustment(VideoAdjustmentKind kind, double rawValue, TextBlock valueLabel)
    {
        if (!_videoReady)
            return;
        double value = Math.Round(VideoAdjustments.Normalize(rawValue));
        valueLabel.Text = FormatVideoAdjustment(value);
        App.Settings.Current.SetVideoAdjustment(kind, value);
        App.Settings.Save(); // raises Changed so every open player applies the new mpv value live
    }

    private void ResetVideoAdjustment(VideoAdjustmentKind kind, Slider slider, TextBlock valueLabel)
    {
        if (Math.Abs(slider.Value - VideoAdjustments.Neutral) < 0.005)
            ChangeVideoAdjustment(kind, VideoAdjustments.Neutral, valueLabel);
        else
            slider.Value = VideoAdjustments.Neutral; // ValueChanged owns persistence/live apply
    }

    private void OnBrightnessChanged(object sender, RangeBaseValueChangedEventArgs e)
        => ChangeVideoAdjustment(VideoAdjustmentKind.Brightness, e.NewValue, BrightnessValue);
    private void OnContrastChanged(object sender, RangeBaseValueChangedEventArgs e)
        => ChangeVideoAdjustment(VideoAdjustmentKind.Contrast, e.NewValue, ContrastValue);
    private void OnSaturationChanged(object sender, RangeBaseValueChangedEventArgs e)
        => ChangeVideoAdjustment(VideoAdjustmentKind.Saturation, e.NewValue, SaturationValue);
    private void OnGammaChanged(object sender, RangeBaseValueChangedEventArgs e)
        => ChangeVideoAdjustment(VideoAdjustmentKind.Gamma, e.NewValue, GammaValue);

    private void OnBrightnessReset(object sender, RoutedEventArgs e)
        => ResetVideoAdjustment(VideoAdjustmentKind.Brightness, BrightnessSlider, BrightnessValue);
    private void OnContrastReset(object sender, RoutedEventArgs e)
        => ResetVideoAdjustment(VideoAdjustmentKind.Contrast, ContrastSlider, ContrastValue);
    private void OnSaturationReset(object sender, RoutedEventArgs e)
        => ResetVideoAdjustment(VideoAdjustmentKind.Saturation, SaturationSlider, SaturationValue);
    private void OnGammaReset(object sender, RoutedEventArgs e)
        => ResetVideoAdjustment(VideoAdjustmentKind.Gamma, GammaSlider, GammaValue);

    private bool _audioReady; // suppress the Toggled that fires while we set the initial toggle state

    private void LoadAudio()
    {
        int v = App.Settings.Current.DefaultVolume;
        StyleSegment(Vol50, v == 50);
        StyleSegment(Vol75, v == 75);
        StyleSegment(Vol100, v == 100);
        _audioReady = false;
        NormalizeToggle.IsOn = App.Settings.Current.AudioNormalization;
        _audioReady = true;
    }

    private void OnNormalizeToggled(object sender, RoutedEventArgs e)
    {
        if (!_audioReady)
            return; // reflecting the persisted value, not a user change — don't re-save/re-apply
        App.Settings.Current.AudioNormalization = NormalizeToggle.IsOn;
        App.Settings.Save(); // raises Changed → the player applies/removes the audio filter live
    }

    private void OnDefaultVolume(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string t } && int.TryParse(t, out int v))
        {
            App.Settings.Current.DefaultVolume = v;
            App.Settings.Save();
            LoadAudio();
        }
    }

    // ── Playback panel ─────────────────────────────────────────────────

    private void LoadPlayback()
    {
        ResumeToggle.Toggled -= OnResumeToggled;
        ResumeToggle.IsOn = App.Settings.Current.ResumePlayback;
        ResumeToggle.Toggled += OnResumeToggled;
        HidePausedToggle.Toggled -= OnHidePausedToggled;
        HidePausedToggle.IsOn = App.Settings.Current.HideControlsWhenPaused;
        HidePausedToggle.Toggled += OnHidePausedToggled;
        RefreshPlayback();
    }

    private void RefreshPlayback()
    {
        var s = App.Settings.Current;
        StyleSegment(Speed075, Math.Abs(s.DefaultSpeed - 0.75) < 0.001);
        StyleSegment(Speed100, Math.Abs(s.DefaultSpeed - 1.0) < 0.001);
        StyleSegment(Speed125, Math.Abs(s.DefaultSpeed - 1.25) < 0.001);
        StyleSegment(Speed150, Math.Abs(s.DefaultSpeed - 1.5) < 0.001);
        StyleSegment(Speed200, Math.Abs(s.DefaultSpeed - 2.0) < 0.001);
        StyleSegment(Skip5, s.SkipStep == 5);
        StyleSegment(Skip10, s.SkipStep == 10);
        StyleSegment(Skip30, s.SkipStep == 30);
    }

    private void OnResumeToggled(object sender, RoutedEventArgs e)
    {
        App.Settings.Current.ResumePlayback = ResumeToggle.IsOn;
        App.Settings.Save();
    }

    private void OnHidePausedToggled(object sender, RoutedEventArgs e)
    {
        App.Settings.Current.HideControlsWhenPaused = HidePausedToggle.IsOn;
        App.Settings.Save();
    }

    private void OnSpeedDefault(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string t } &&
            double.TryParse(t, System.Globalization.NumberStyles.Any, System.Globalization.CultureInfo.InvariantCulture, out double v))
        {
            App.Settings.Current.DefaultSpeed = v;
            App.Settings.Save();
            RefreshPlayback();
        }
    }

    private void OnSkipStep(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string t } && int.TryParse(t, out int v))
        {
            App.Settings.Current.SkipStep = v;
            App.Settings.Save();
            RefreshPlayback();
        }
    }

    // ── Integration panel (file-type associations) ─────────────────────

    // Sourced from the single MediaFormats source of truth so the association checkboxes can't drift from the
    // formats the player actually recognizes — a format added there is immediately registrable here too.
    private static readonly string[] VideoExts = OkPlayer.Core.MediaFormats.VideoExtensions.ToArray();
    private static readonly string[] AudioExts = OkPlayer.Core.MediaFormats.AudioExtensions.ToArray();
    private readonly FileAssociationService _assoc = new();
    private bool _assocBuilt;

    // Retention dropdown index → days kept (0 = forever). Order matches the ComboBoxItems in XAML.
    private static readonly int[] RetentionDays = { 0, 7, 30, 90, 365 };
    private bool _retentionReady; // suppress the SelectionChanged that fires while we set the initial index

    private void LoadRetention()
    {
        // Reflect the persisted retention window without firing OnRetentionChanged.
        _retentionReady = false;
        int days = App.Settings.Current.HistoryRetentionDays;
        int idx = Array.IndexOf(RetentionDays, days);
        RetentionCombo.SelectedIndex = idx >= 0 ? idx : 0; // unknown value falls back to "Forever"
        _retentionReady = true;
    }

    private void LoadIntegration()
    {
        LoadRetention();
        LoadScribe();
        if (_assocBuilt)
        {
            RefreshAssocChecks();
            return;
        }
        BuildAssoc(AssocVideoPanel, VideoExts);
        BuildAssoc(AssocAudioPanel, AudioExts);
        _assocBuilt = true;
    }

    private void LoadScribe()
    {
        ScribeServerBox.Text = ScribeConnection.Server;
        ScribeTokenBox.Password = "";
        ScribeTokenBox.PlaceholderText = ScribeConnection.HasToken ? "Entered for this session" : "Access token";
        ScribeForgetButton.IsEnabled = ScribeConnection.Server.Length > 0;
        ScribeStatus.Text = "";
    }

    private void OnScribeSave(object sender, RoutedEventArgs e)
    {
        try
        {
            ScribeConnection.Configure(ScribeServerBox.Text, ScribeTokenBox.Password);
            LoadScribe();
            ScribeStatus.Text = "Saved";
        }
        catch (ScribeException ex)
        {
            ScribeStatus.Text = ex.Message;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            ScribeStatus.Text = "Couldn't save the server";
        }
    }

    private void OnScribeForget(object sender, RoutedEventArgs e)
    {
        try
        {
            ScribeConnection.Forget();
            LoadScribe();
            ScribeStatus.Text = "Server removed";
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            ScribeStatus.Text = "Couldn't remove the server";
        }
    }

    private void OnRetentionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_retentionReady)
            return;
        int idx = RetentionCombo.SelectedIndex;
        int days = idx >= 0 && idx < RetentionDays.Length ? RetentionDays[idx] : 0;
        App.Settings.Current.HistoryRetentionDays = days;
        bool saved = App.Settings.Save();
        int kept = App.Settings.SavedRetentionDays;
        int pruned = saved ? App.History.PruneOlderThan(kept) : 0; // apply the new window immediately
        HistoryStatus.Text = HistoryFormat.RetentionChangeLabel(saved, kept, pruned);
    }

    private async void OnClearHistory(object sender, RoutedEventArgs e)
    {
        var dialog = new ContentDialog
        {
            Title = "Clear watch history?",
            Content = "This removes all resume positions, Continue Watching entries, bookmarks, your added chapters, and what you watched or marked as viewed on the YouTube page. This can't be undone.",
            PrimaryButtonText = "Clear",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = Content.XamlRoot,
            RequestedTheme = ((FrameworkElement)Content).ActualTheme,
        };
        try
        {
            if (await dialog.ShowAsync() != ContentDialogResult.Primary)
                return;
        }
        catch { return; } // another dialog is already open — ignore the concurrent open
        int? removed = App.History.Clear();
        HistoryStatus.Text = removed is null ? "Nothing cleared: the history could not be saved. Try again"
            : removed == 0 ? "History was already empty"
            : $"Cleared {removed} item{(removed == 1 ? "" : "s")}";
    }

    private void BuildAssoc(Panel host, string[] exts)
    {
        foreach (string ext in exts)
        {
            var cb = new CheckBox { Content = ext, Tag = ext, FontSize = 12.5, MinWidth = 0, MinHeight = 34, IsChecked = _assoc.IsAssigned(ext) };
            cb.Checked += OnAssocToggle;
            cb.Unchecked += OnAssocToggle;
            host.Children.Add(cb);
        }
    }

    private void RefreshAssocChecks()
    {
        foreach (Panel host in new[] { (Panel)AssocVideoPanel, AssocAudioPanel })
            foreach (var child in host.Children)
                if (child is CheckBox { Tag: string ext } cb)
                {
                    cb.Checked -= OnAssocToggle;
                    cb.Unchecked -= OnAssocToggle;
                    cb.IsChecked = _assoc.IsAssigned(ext); // re-sync without firing the toggle handler
                    cb.Checked += OnAssocToggle;
                    cb.Unchecked += OnAssocToggle;
                }
    }

    private void OnAssocToggle(object sender, RoutedEventArgs e)
    {
        if (sender is not CheckBox { Tag: string ext } cb)
            return;
        try
        {
            if (cb.IsChecked == true)
            {
                _assoc.Assign(ext);
                // Honest status: our default pointer is set, but a hash-protected UserChoice (if Windows pinned
                // this type to another app) still wins. Tell the user instead of implying it just took effect.
                AssocStatus.Text = _assoc.HasForeignUserChoice(ext)
                    ? $"Set — but Windows still has {ext} pinned; use “Open Windows Default Apps” to switch it"
                    : "Updated";
            }
            else
            {
                _assoc.Unassign(ext);
                AssocStatus.Text = "Updated";
            }
            _assoc.NotifyShell();
        }
        catch
        {
            AssocStatus.Text = "Couldn't update";
            cb.IsChecked = _assoc.IsAssigned(ext);
        }
    }

    private void OnAssocSelectAll(object sender, RoutedEventArgs e) => SetAllAssoc(true);
    private void OnAssocClearAll(object sender, RoutedEventArgs e) => SetAllAssoc(false);

    /// <summary>Assign or unassign OK Player for every listed type in one go, so the user doesn't tick (or untick)
    /// each extension by hand. Updates the registry once per type, ticks the boxes without re-firing the per-box
    /// handler, then notifies the shell a single time — including after a partial failure, since some writes may
    /// already have landed.</summary>
    private void SetAllAssoc(bool on)
    {
        try
        {
            int pinned = 0; // types Windows hash-pinned to another app — our pointer can't override those
            foreach (Panel host in new[] { (Panel)AssocVideoPanel, AssocAudioPanel })
                foreach (var child in host.Children)
                    if (child is CheckBox { Tag: string ext } cb)
                    {
                        if (on) { _assoc.Assign(ext); if (_assoc.HasForeignUserChoice(ext)) pinned++; }
                        else _assoc.Unassign(ext);
                        cb.Checked -= OnAssocToggle;
                        cb.Unchecked -= OnAssocToggle;
                        cb.IsChecked = on;
                        cb.Checked += OnAssocToggle;
                        cb.Unchecked += OnAssocToggle;
                    }
            AssocStatus.Text = !on ? "All types cleared"
                : pinned == 0 ? "All types registered — open Windows Default Apps and pick OK Player to set it as default"
                : $"Registered — {pinned} type(s) are pinned by Windows; use “Open Windows Default Apps” to switch them";
        }
        catch
        {
            AssocStatus.Text = "Couldn't update";
            RefreshAssocChecks();
        }
        finally
        {
            // A partial bulk update still mutated the registry — refresh the shell regardless so Explorer /
            // Default Apps don't keep showing the pre-change state for the writes that did land.
            _assoc.NotifyShell();
        }
    }

    private void OnOpenDefaultApps(object sender, RoutedEventArgs e) => FileAssociationService.OpenWindowsDefaultApps();

    // ── Advanced panel (the raw-mpv-config escape hatch) ───────────────

    // Reloads each time the Advanced tab is shown (matching the old raw-TextBox behaviour); a theme restyle
    // deliberately does NOT call this, so it can't discard unsaved edits (see OnActualThemeChanged).
    private void LoadMpvConf()
    {
        MpvOptions.Clear();
        try
        {
            string text = string.Empty;
            if (!_mpvConf.Read(read => text = read))
            {
                MpvConfStatus.Text = MpvConfBusy;
                return;
            }
            // Comments and blank lines are dropped — the editor is key/value only (acceptable for v1). An
            // empty/absent file yields no rows.
            foreach (MpvOption opt in MpvConfText.Parse(text))
                MpvOptions.Add(new MpvOptionRow(opt.Key, opt.Value));
        }
        catch { /* unreadable file — start from an empty editor rather than throw */ }
        MpvConfStatus.Text = string.Empty;
    }

    // Knows whether mpv.conf was read: the editor would otherwise save its empty list over the viewer's options.
    private readonly ViewerFile _mpvConf = new(OkPlayer.Render.MpvVideoPanel.UserConfigPath);
    private const string MpvConfBusy = "mpv.conf can't be read right now. Open this page again to edit it";

    private void OnAddOption(object sender, RoutedEventArgs e)
    {
        // AutoFocus has the new row's key field grab focus once its container is realised (OnRowKeyLoaded);
        // the ItemsControl container isn't available synchronously right after the add.
        MpvOptions.Add(new MpvOptionRow { AutoFocus = true });
    }

    private void OnRemoveOption(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { DataContext: MpvOptionRow row })
            MpvOptions.Remove(row);
    }

    // One-shot: only the just-added row (AutoFocus set) grabs focus; rows loaded from disk load with it clear.
    private void OnRowKeyLoaded(object sender, RoutedEventArgs e)
    {
        if (sender is TextBox { DataContext: MpvOptionRow { AutoFocus: true } row } box)
        {
            row.AutoFocus = false;
            box.Focus(FocusState.Programmatic);
        }
    }

    private void OnMpvConfSave(object sender, RoutedEventArgs e)
    {
        if (_mpvConf.Unread)
        {
            MpvConfStatus.Text = MpvConfBusy;
            return;
        }
        try
        {
            string path = OkPlayer.Render.MpvVideoPanel.UserConfigPath;
            // Don't persist protected options. The engine loader skips them anyway (they're flagged "ignored"
            // in the UI), so writing them back would leave the saved mpv.conf contradicting that hint and
            // mislead anyone hand-editing the file. Drop them here so the file only holds options that apply.
            string text = MpvConfText.Serialize(
                MpvOptions.Where(r => !OkPlayer.Render.MpvVideoPanel.IsProtectedOption(r.Key))
                          .Select(r => new MpvOption(r.Key, r.Value)));
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            MpvConfStatus.Text = _mpvConf.Write(text) ? "Saved · restart to apply" : "Couldn't save";
        }
        catch
        {
            MpvConfStatus.Text = "Couldn't save";
        }
    }

    private void OnOpenConfigFolder(object sender, RoutedEventArgs e)
    {
        try
        {
            string dir = Path.GetDirectoryName(OkPlayer.Render.MpvVideoPanel.UserConfigPath)!;
            Directory.CreateDirectory(dir);
            System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(dir) { UseShellExecute = true });
        }
        catch { /* best effort */ }
    }

    // ── Appearance panel ───────────────────────────────────────────────

    private void LoadAppearance() => RefreshAppearance();

    private void RefreshAppearance()
    {
        var s = App.Settings.Current;
        ResolvedAppearance appearance = AccentManager.Appearance;
        AppearancePalette palette = AppearancePalettes.Parse(s.Palette);
        StylePalette(PaletteBeFeastBtn, PaletteBeFeastSwatch, AppearancePalette.BeFeast,
            ResolvedPalette.BeFeastLight, ResolvedPalette.BeFeastDark);
        StylePalette(PaletteRivieraBtn, PaletteRivieraSwatch, AppearancePalette.Riviera,
            ResolvedPalette.Riviera, ResolvedPalette.Riviera);
        StylePalette(PaletteAzureBtn, PaletteAzureSwatch, AppearancePalette.AzureLight,
            ResolvedPalette.AzureLight, ResolvedPalette.AzureLight);
        StylePalette(PaletteScopeBtn, PaletteScopeSwatch, AppearancePalette.Scope,
            ResolvedPalette.Scope, ResolvedPalette.Scope);
        StylePalette(PaletteAutoBtn, PaletteAutoSwatch, AppearancePalette.Auto, appearance.Light, appearance.Dark);
        PaletteDetail.Text = palette switch
        {
            AppearancePalette.Riviera => "Light palette with coastal teal accents.",
            AppearancePalette.AzureLight => "Light palette with clear sky blue accents.",
            AppearancePalette.Scope => "Dark palette with warm plum surfaces and apricot accents.",
            AppearancePalette.Auto => $"Follows Windows: {AppearancePalettes.DisplayName(appearance.Light)} in light mode, "
                + $"{AppearancePalettes.DisplayName(appearance.Dark)} in dark mode.",
            _ => "The default palette, in light or dark.",
        };
        // Only BeFeast has both a light and a dark side to choose from.
        ModeSection.Visibility = palette == AppearancePalette.BeFeast ? Visibility.Visible : Visibility.Collapsed;
        AppearanceMode mode = AppearancePalettes.ParseMode(s.Theme);
        StyleSegment(ThemeLightBtn, mode == AppearanceMode.Light);
        StyleSegment(ThemeDarkBtn, mode == AppearanceMode.Dark);
        StyleSegment(ThemeAutoBtn, mode == AppearanceMode.Auto);
        // Anything but "System" resolves to the app palette, exactly as AccentManager does.
        bool brand = s.AccentSource != "System";
        StyleCard(AccentBrandBtn, brand);
        StyleCard(AccentSystemBtn, !brand);
        // Preview the real Windows accent on the System card and the app accent on the other, so the two
        // options read as distinct choices instead of two identical swatches.
        BrandAccentSwatch.Background = new SolidColorBrush(
            AccentManager.ToColor(AppearancePalettes.Colors(appearance.Active).Accent));
        BrandAccentText.Text = AppearancePalettes.AccentLabel(appearance.Active);
        NameChoice(AccentBrandBtn, BrandAccentText.Text, brand);
        NameChoice(AccentSystemBtn, "System accent", !brand);
        SystemAccentSwatch.Background = new SolidColorBrush(_ui.GetColorValue(Windows.UI.ViewManagement.UIColorType.Accent));
    }

    /// <summary>What a screen reader says for a card made of a swatch and a text.</summary>
    private static void NameChoice(Button card, string name, bool selected)
    {
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(card, name);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetItemStatus(card, selected ? "Selected" : string.Empty);
    }

    /// <summary>One palette card: a swatch of the light and dark canvas with an accent dot, outlined when chosen.</summary>
    private void StylePalette(Button card, Border swatch, AppearancePalette option, ResolvedPalette left, ResolvedPalette right)
    {
        bool selected = AppearancePalettes.Parse(App.Settings.Current.Palette) == option;
        StyleCard(card, selected);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetItemStatus(card, selected ? "Selected" : string.Empty);
        BrandThemeColors a = AppearancePalettes.Colors(left), b = AppearancePalettes.Colors(right);
        var split = new LinearGradientBrush
        {
            StartPoint = new Windows.Foundation.Point(0, 0),
            EndPoint = new Windows.Foundation.Point(1, 0),
        };
        split.GradientStops.Add(new GradientStop { Color = AccentManager.ToColor(a.Canvas), Offset = 0.5 });
        split.GradientStops.Add(new GradientStop { Color = AccentManager.ToColor(b.Canvas), Offset = 0.5 });
        swatch.Background = split;
        swatch.BorderBrush = new SolidColorBrush(AccentManager.ToColor(a.Border));
        swatch.Child = new Microsoft.UI.Xaml.Shapes.Ellipse
        {
            Width = 12,
            Height = 12,
            Fill = new SolidColorBrush(AccentManager.ToColor(a.Accent)),
        };
    }

    private void StyleSegment(Button b, bool selected)
    {
        // The selected "pill" must lift off the track in both themes: a light card on light Mica, a
        // translucent-white pill on dark (the system card fill is too faint there). Pair it with the
        // theme-aware accent text so the label stays readable (the light-theme accent text is too dark on dark).
        b.FontWeight = selected ? FontWeights.SemiBold : FontWeights.Normal;
        if (HighContrast)
        {
            b.Background = selected ? Res("OkAccentBrush", Accent) : Transparent;
            b.Foreground = Res(selected ? "OkOnAccentBrush" : "OkTextBodyBrush", AccentText);
            return;
        }
        // More white than this would take the contrast of the accent text below 4.5.
        b.Background = selected
            ? (IsDark ? new SolidColorBrush(Color.FromArgb(0x1A, 0xFF, 0xFF, 0xFF))
                    : Res("CardBackgroundFillColorDefaultBrush", new SolidColorBrush(Colors.White)))
            : Transparent;
        b.Foreground = selected
            ? Res("OkAccentTextBrush", AccentText)
            : Res("OkTextBodyBrush", new SolidColorBrush(Color.FromArgb(0xDE, 0, 0, 0)));
    }

    private void StyleCard(Button b, bool selected)
    {
        // Use the live accent brushes so the selected card previews the chosen accent (system or app palette),
        // not a hardcoded swatch.
        b.BorderBrush = selected ? Res("OkAccentBrush", Accent) : Res("OkStrokeBrush", new SolidColorBrush(Color.FromArgb(0x14, 0, 0, 0)));
        b.BorderThickness = new Thickness(selected ? 1.5 : 1);
        b.Background = selected ? Res("OkAccentTintBrush", AccentTint) : Transparent;
    }

    private void OnPaletteBeFeast(object sender, RoutedEventArgs e) => SetPalette(AppearancePalette.BeFeast);
    private void OnPaletteRiviera(object sender, RoutedEventArgs e) => SetPalette(AppearancePalette.Riviera);
    private void OnPaletteAzure(object sender, RoutedEventArgs e) => SetPalette(AppearancePalette.AzureLight);
    private void OnPaletteScope(object sender, RoutedEventArgs e) => SetPalette(AppearancePalette.Scope);
    private void OnPaletteAuto(object sender, RoutedEventArgs e) => SetPalette(AppearancePalette.Auto);

    private void SetPalette(AppearancePalette palette)
    {
        AppearancePalettes.Select(App.Settings.Current, palette);
        App.Settings.Save();   // raises Changed → the brushes recolour, then both windows re-apply
        RefreshAppearance();
    }

    private void OnThemeLight(object sender, RoutedEventArgs e) => SetTheme("Light");
    private void OnThemeDark(object sender, RoutedEventArgs e) => SetTheme("Dark");
    private void OnThemeAuto(object sender, RoutedEventArgs e) => SetTheme("Auto");

    private void SetTheme(string theme)
    {
        App.Settings.Current.Theme = theme;
        App.Settings.Save();   // raises Changed → this + the player window re-apply
        RefreshAppearance();
    }

    private void OnAccentSystem(object sender, RoutedEventArgs e) => SetAccent("System");
    private void OnAccentBrand(object sender, RoutedEventArgs e) => SetAccent(AppSettings.BrandAccentSource);

    private void SetAccent(string source)
    {
        App.Settings.Current.AccentSource = source; // live accent swap is a later refinement; persist + reflect now
        App.Settings.Save();
        RefreshAppearance();
    }

    private static readonly SolidColorBrush Transparent = new(Colors.Transparent);
    private static readonly SolidColorBrush Accent = new(AccentManager.ToColor(AccentPalette.Brand.AccentLight));
    private static readonly SolidColorBrush AccentText = new(AccentManager.ToColor(AccentPalette.Brand.TextLight));
    private static readonly SolidColorBrush AccentTint = new(AccentManager.ToColor(AccentPalette.Brand.TintLight));

    /// <summary>The theme this window shows. The first page is built before the window is on the screen, and until then
    /// its elements report the mode of Windows, whatever theme they were given.</summary>
    private bool IsDark => AccentManager.RequestedTheme switch
    {
        ElementTheme.Dark => true,
        ElementTheme.Light => false,
        _ => (Content as FrameworkElement)?.ActualTheme == ElementTheme.Dark,
    };

    private bool HighContrast =>
        (_themeSettings ??= Microsoft.UI.System.ThemeSettings.CreateForWindowId(AppWindow.Id)).HighContrast;

    /// <summary>The brush for the theme this window shows. The application's own lookup answers for the light or dark
    /// mode of Windows: a dark player on a light Windows got the dark text of the light theme on its dark buttons. It is
    /// right in high contrast, which only Windows turns on, and for a key that no theme has.</summary>
    private Brush Res(string key, Brush fallback)
    {
        if (!HighContrast
            && AccentManager.ThemedBrush(key, IsDark ? ElementTheme.Dark : ElementTheme.Light) is { } themed)
            return themed;
        return Application.Current.Resources.TryGetValue(key, out var found) && found is Brush brush ? brush : fallback;
    }
}

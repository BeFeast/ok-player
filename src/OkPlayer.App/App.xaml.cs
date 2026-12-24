using System;
using System.Reflection;
using System.Runtime.InteropServices;
using Microsoft.UI.Xaml;
using Microsoft.Windows.AppLifecycle;
using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.App;

/// <summary>Application entry point. The generated Main bootstraps the Windows App SDK runtime
/// (unpackaged) before this type is constructed.</summary>
public partial class App : Application
{
    // Redirected launches arrive on a background thread, maybe before OnLaunched (UI thread) has built the window.
    private readonly LaunchHandoff _launches = new();

    /// <summary>The one shared user-settings instance (single source of truth across all windows).</summary>
    public static SettingsService Settings { get; } = new();

    /// <summary>The one shared watch-history instance (single source of truth across all windows), so a
    /// "Clear history" from Settings is reflected by the player's recents without a stale second copy.</summary>
    public static HistoryService History { get; } = new();

    /// <summary>Karaoke, with the service that Settings names and the songs that History marks. The player gives it its
    /// engine and closes it.</summary>
    public static KaraokeSession Karaoke { get; } = new(
        AppFolder(Environment.SpecialFolder.ApplicationData), AppFolder(Environment.SpecialFolder.LocalApplicationData),
        FfmpegRunner.FindFile, Log.Warn);

    private static string AppFolder(Environment.SpecialFolder folder) =>
        System.IO.Path.Combine(Environment.GetFolderPath(folder), "OkPlayer");

    /// <summary>The version this build reports about itself, together with whether that string is the
    /// complete package version (#694). The informational assembly version is stamped from the same
    /// csproj <c>&lt;Version&gt;</c> that <c>installer/build-velopack.ps1</c> packs, so it carries the
    /// prerelease tail — <c>0.11.0-beta.0.15</c> — that the numeric assembly version drops. Only when
    /// that attribute cannot be read does this fall back to the truncated <c>Major.Minor.Build</c>
    /// form, and then it says so, so the update ordering refuses to conclude anything the missing
    /// tail would decide instead of reading a truncated <c>0.11.0</c> as a stable release newer than
    /// the candidate that is actually running.</summary>
    public static ReportedVersion RunningVersion { get; } = GetRunningVersion();

    /// <summary>App version for display, from <see cref="RunningVersion"/> — the full package version
    /// where the build can name it. Shown in Settings → Advanced (About) and the diagnostics text.</summary>
    public static string AppVersion { get; } = RunningVersion.Text;

    /// <summary>The auto-update service (Velopack) driving the shared update lifecycle. A background check runs
    /// once on launch; on a dev or portable build it is an unmanaged install whose surfaces say updates are
    /// disabled. Shared so Settings → About and the player's update banner read one state.
    /// Declared after <see cref="RunningVersion"/> on purpose: static field initializers run in declaration
    /// order, and this one reads that version.</summary>
    public static UpdateService Updates { get; } = new();

    /// <summary>The release channel this build updates from — every build is a pre-1.0 beta for now, so the feed
    /// is the repo's GitHub pre-releases. Surfaced in Settings → About.</summary>
    public const string ReleaseChannel = "beta";

    /// <summary>libmpv's human version string (e.g. "mpv 0.39.0"), captured off-thread when the engine
    /// attaches; null until then. Cosmetic — read by the Settings About block. Setting it raises
    /// <see cref="MpvVersionChanged"/> so an already-open Settings window can refresh its engine line.</summary>
    public static string? MpvVersion
    {
        get => _mpvVersion;
        set { _mpvVersion = value; MpvVersionChanged?.Invoke(); }
    }
    private static string? _mpvVersion;

    /// <summary>Raised when <see cref="MpvVersion"/> is set — which happens off the UI thread at engine
    /// attach, possibly after a Settings window is already open. Handlers must marshal to their own
    /// dispatcher before touching UI.</summary>
    public static event Action? MpvVersionChanged;

    private static ReportedVersion GetRunningVersion()
    {
        try
        {
            // "0.11.0-beta.0.15+ab12cd3" → "0.11.0-beta.0.15": the build metadata after '+' is the
            // git SHA (see GitSha), never part of the package version Velopack releases under.
            string? informational = typeof(App).Assembly
                .GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
            if (!string.IsNullOrWhiteSpace(informational))
            {
                int plus = informational.IndexOf('+');
                string full = (plus >= 0 ? informational[..plus] : informational).Trim();
                if (full.Length > 0)
                    return ReportedVersion.Complete(full);
            }
        }
        catch { /* fall through to the assembly version */ }
        try
        {
            // Major.Minor.Build only: the assembly version has nowhere to keep a prerelease tail, so
            // whatever it returns is truncated and is reported as such.
            var v = typeof(App).Assembly.GetName().Version;
            return v is null
                ? ReportedVersion.Complete(string.Empty)
                : ReportedVersion.Truncated($"{v.Major}.{v.Minor}.{v.Build}");
        }
        catch { return ReportedVersion.Complete(string.Empty); }
    }

    /// <summary>Short git SHA the build was produced from (e.g. "ab12cd3", or "ab12cd3-dirty" when the working
    /// tree had uncommitted changes); empty when built outside a git checkout. Parsed from the build-metadata
    /// suffix of AssemblyInformationalVersion, which the csproj StampGitShaRevision target stamps. Shown in
    /// Settings → Advanced (About) so a stale build or a build off the wrong branch is obvious — the dirty-build
    /// failure mode this guards against.</summary>
    public static string GitSha { get; } = GetGitSha();

    private static string GetGitSha()
    {
        try
        {
            string? info = typeof(App).Assembly
                .GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
            int plus = info?.IndexOf('+') ?? -1;
            return plus >= 0 ? info![(plus + 1)..] : string.Empty;
        }
        catch { return string.Empty; }
    }

    public App()
    {
        InitializeComponent();
        // Last-resort XAML exception sink — log it, but don't change crash behaviour (leave Handled=false).
        UnhandledException += (_, e) => Log.Exception("App.UnhandledException", e.Exception);
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        Log.Step("App.OnLaunched: start");
        // Load the shared Rust core (okp_ffi.dll) and record whether it is usable. A dev build may come
        // without it, so a failure is only logged. Off the UI thread (disk I/O).
        System.Threading.Tasks.Task.Run(LogSharedCore);
        // Point the render layer's diagnostic sinks at the file logger BEFORE the video panel is created, so a
        // hang inside GL/D3D/libmpv init (which throws nothing) is still pinned to its last breadcrumb, and
        // mpv's own warnings land in the same file.
        OkPlayer.Render.MpvVideoPanel.Diagnostics = Log.Step;
        OkPlayer.Render.MpvVideoPanel.MpvLogMessage = Log.Mpv;
        // apply engine-init settings before the video panel is created
        OkPlayer.Render.MpvVideoPanel.HardwareDecoding = Settings.Current.HardwareDecoding;
        Log.Step($"settings: hwdec={Settings.Current.HardwareDecoding}, theme={Settings.Current.Theme}");
        History.PruneOlderThan(Settings.SavedRetentionDays); // honour the retention window on launch
        // Fill the palette brushes and resolve the accent (app palette or the live Windows system accent) before first render.
        AccentManager.Initialize();
        Settings.Changed += AccentManager.Apply; // re-apply when the accent source is toggled in Settings
        Log.Step("GetLaunchTarget (File.Exists on argv)");
        LaunchTarget launch = GetLaunchTarget();
        Log.Step($"launch target: file={(launch.File is not null)}, resume={(launch.Resume is not null)}");
        Log.Step("MainWindow ctor: start");
        var mw = new MainWindow(launch);
        Log.Step("MainWindow ctor: done");
        mw.Activate();
        Log.Step("MainWindow activated");
        Log.StartUiWatchdog(mw.DispatcherQueue); // watch for the "window froze" symptom from here on
        _launches.Ready(redirected => mw.DispatcherQueue.TryEnqueue(() => mw.OpenRedirected(redirected)));
        // Fire-and-forget background update check: ask GitHub whether a newer release exists and pre-download it
        // (off the UI thread, failure-silent). Gated on the user preference; also a no-op on dev/portable builds
        // and until the Velopack feed is live.
        if (Settings.Current.AutoCheckUpdates)
            _ = Updates.CheckAndDownloadAsync();
        // If a Velopack update moved the install path, repoint the file-type association command at this exe so a
        // double-click still launches the current build. Off the UI thread (registry I/O); logged; no-op when the
        // user has no associations registered or the path already matches.
        System.Threading.Tasks.Task.Run(() =>
        {
            try
            {
                if (new FileAssociationService().RefreshCommandIfStale())
                    Log.Info("file associations: open-command refreshed to the current exe path");
            }
            catch (Exception ex) { Log.Warn("file associations: refresh failed: " + ex.Message); }
        });
    }

    private static void LogSharedCore()
    {
        try
        {
            if (OkpCore.TryLoad(out var failure))
                Log.Info($"shared core: {OkpCore.LibraryFileName} loaded, ABI version {OkpCore.ExpectedAbiVersion}");
            else
                Log.Warn($"shared core: not used, {failure.Failure}: {failure.Message}"
                    + (failure.InnerException is { } cause ? $" ({cause.Message})" : ""));
        }
        catch (Exception ex) { Log.Exception("shared core", ex); }
    }

    /// <summary>What the command line of this process names: "Open with", a file association, or a companion library.
    /// Unpackaged apps receive it there, not in the activation arguments.</summary>
    private static LaunchTarget GetLaunchTarget()
    {
        try
        {
            string[] argv = Environment.GetCommandLineArgs();
            return LaunchTarget.Of(argv.Length > 1 ? argv[1..] : Array.Empty<string>());
        }
        catch { return new LaunchTarget(null); } // never let argv parsing block startup
    }

    /// <summary>A second launch redirected its activation here (single instance — see <see cref="Program"/>). Open what
    /// it names in the running window, or just bring that forward. Runs on a background thread.</summary>
    public void OnRedirectedActivation(AppActivationArguments args) => _launches.Arrived(ReadRedirected(args));

    /// <summary>Unpackaged apps get the command line of the other process on the AppLifecycle Launch arguments (unlike
    /// the empty XAML OnLaunched args).</summary>
    private static LaunchTarget ReadRedirected(AppActivationArguments args)
    {
        try
        {
            if (args.Data is Windows.ApplicationModel.Activation.ILaunchActivatedEventArgs launch)
                return LaunchTarget.OfCommandLine(Tokenize(launch.Arguments), Environment.ProcessPath ?? string.Empty);
        }
        catch { /* malformed args -> just surface the window */ }
        return new LaunchTarget(null);
    }

    /// <summary>Split a raw Win32 command-line string into argv via CommandLineToArgvW (correct quote/space
    /// handling), so a path containing spaces survives intact.</summary>
    private static string[] Tokenize(string commandLine)
    {
        if (string.IsNullOrEmpty(commandLine))
            return Array.Empty<string>();
        IntPtr argv = CommandLineToArgvW(commandLine, out int argc);
        if (argv == IntPtr.Zero)
            return Array.Empty<string>();
        try
        {
            var result = new string[argc];
            for (int i = 0; i < argc; i++)
                result[i] = Marshal.PtrToStringUni(Marshal.ReadIntPtr(argv, i * IntPtr.Size)) ?? string.Empty;
            return result;
        }
        finally { LocalFree(argv); }
    }

    [DllImport("shell32.dll", SetLastError = true)]
    private static extern IntPtr CommandLineToArgvW([MarshalAs(UnmanagedType.LPWStr)] string lpCmdLine, out int pNumArgs);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr hMem);
}

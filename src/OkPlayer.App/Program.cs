using System;
using System.Threading;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.Windows.AppLifecycle;
using OkPlayer.App.Services;
using Velopack;

namespace OkPlayer.App;

/// <summary>The process entry point. Replaces the SDK's generated <c>Main</c> (see
/// <c>DISABLE_XAML_GENERATED_MAIN</c> in the csproj) so we can make OK Player single-instance: a second launch
/// — e.g. double-clicking another file in Explorer, or a file association — forwards its activation to the
/// already-running instance instead of spawning a second window. Without this, every double-click opened a new
/// process.</summary>
public static class Program
{
    [STAThread]
    private static int Main(string[] args)
    {
        // VERY FIRST — before any of our own startup. During install/update/uninstall Velopack relaunches this
        // exe with --veloapp-* hook arguments; Run() detects them, executes the matching fast-exit hook, and
        // exits the process from inside this call. Anything placed above it would run on every hook invocation
        // (and could trip the hooks' hard timeouts), so all our real startup lives strictly after it. On a normal
        // user launch Run() does nothing and returns. No-ops on dev/portable builds (not Velopack-installed).
        VelopackApp.Build()
            .SetAutoApplyOnStartup(false)        // we apply on the user's terms (a restart prompt), never silently on launch
            .Run();
        // NB: the file-type ProgID is repointed at the current exe on normal startup (App.OnLaunched), not via a
        // Velopack first-run hook — so the refresh runs after Log.Init (failures are logged) and on EVERY launch,
        // covering an updated install path regardless of when Velopack's hooks fire.

        // Reached only on a genuine user launch (hook launches already exited inside Run() above).
        // Diagnostics first — before anything can fault — so a launch-time crash/hang is on disk. Best-effort.
        Log.Init();
        Log.InstallGlobalHandlers();
        Log.Step("Program.Main: start");

        WinRT.ComWrappersSupport.InitializeComWrappers();

        // Failsafe: any failure inside the single-instance path falls through to a normal launch, so a quirk in
        // the AppLifecycle plumbing can never stop the app from starting (worst case = the old multi-instance
        // behaviour, never a non-starting app).
        try
        {
            if (RedirectToPrimaryInstance(args))
            {
                Log.Step("single-instance: redirected to primary; this process exits");
                return 0; // we handed this launch to the running instance; this process exits
            }
        }
        catch (Exception ex) { Log.Exception("RedirectToPrimaryInstance", ex); /* fall through to a normal launch */ }

        Log.Step("Application.Start");
        Application.Start(p =>
        {
            var context = new DispatcherQueueSynchronizationContext(DispatcherQueue.GetForCurrentThread());
            SynchronizationContext.SetSynchronizationContext(context);
            DispatcherQueue.GetForCurrentThread().ShutdownStarting += (_, _) => EndProcess();
            _ = new App();
        });
        Log.Step("Application.Start returned (process shutting down)");
        return 0;
    }

    /// <summary>The last window has closed and the player has saved what it had to (<c>PlayerView.Shutdown</c>). End here,
    /// before Windows App SDK takes XAML apart, which it does next: it can end the process with 0xC0000005 when a tooltip
    /// outlives the control it belongs to (<c>ToolTip::UnhookFromXamlIslandRoot</c>). The process goes away with
    /// everything in it anyway, as it does when an update restarts the player.</summary>
    private static void EndProcess()
    {
        // Else the next start removes it. Not Wait: that would throw what went wrong in the removal, here at the exit.
        Task.WaitAny(new[] { YouTubeSignInWindow.ProfileRemoval }, TimeSpan.FromSeconds(2));
        Ending.Now();
    }

    internal static OkPlayer.Core.ProcessEnd Ending { get; } = new(() => OkPlayer.Mpv.MpvContext.Running, () =>
    {
        Log.Step("the last window has closed; this process exits");
        Environment.Exit(0);
    }, EndStuckProcess);

    /// <summary>The UI thread is stuck, or an engine was left alone, and everything is saved. Not <see cref="Environment.Exit"/>: that lets every library
    /// say goodbye, and one whose threads were stopped in the middle of something may wait there for ever.</summary>
    internal static void EndStuckProcess()
    {
        Log.Step("the player could not close by itself; this process is ended");
        System.Diagnostics.Process.GetCurrentProcess().Kill();
    }

    /// <summary>Claim (or find) the single-instance key. If another instance already owns it, forward this
    /// launch's activation to it (so our file opens there) and report <c>true</c> so we exit. Otherwise we are
    /// the primary: wire the handler that later redirects land on, and report <c>false</c> so we start normally.</summary>
    private static bool RedirectToPrimaryInstance(string[] args)
    {
        AppInstance primary = AppInstance.FindOrRegisterForKey("OkPlayer-single-instance");
        if (primary.IsCurrent)
        {
            // The Activated event fires on a background thread; App marshals to the UI thread before touching
            // the window. Application.Current is null now but set by the time a redirect actually arrives.
            primary.Activated += (_, e) => (Application.Current as App)?.OnRedirectedActivation(e);
            return false;
        }

        if (RestartWithFullPaths(args))
            return true;

        AppActivationArguments activation = AppInstance.GetCurrent().GetActivatedEventArgs();
        Log.Step("single-instance: not primary — redirecting activation (blocking)");
        primary.RedirectActivationToAsync(activation).AsTask().GetAwaiter().GetResult();
        Log.Step("single-instance: redirect completed");
        return true;
    }

    /// <summary>A redirect carries the command line and not the folder it was typed in, so the running instance could
    /// not find <c>film.mkv</c>. Start once more with the full path, and let that process redirect.</summary>
    private static bool RestartWithFullPaths(string[] args)
    {
        try
        {
            if (Environment.ProcessPath is not { } program || OkPlayer.Core.LaunchTarget.WithFullPaths(args) is not { } full)
                return false;
            using var again = System.Diagnostics.Process.Start(
                new System.Diagnostics.ProcessStartInfo(program, full) { UseShellExecute = false });
            Log.Step("single-instance: started again with full paths");
            return again is not null;
        }
        catch (Exception ex) { Log.Exception("RestartWithFullPaths", ex); return false; }
    }
}

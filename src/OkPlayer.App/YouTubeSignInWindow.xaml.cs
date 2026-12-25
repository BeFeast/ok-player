using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Web.WebView2.Core;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App;

/// <summary>The player's own window for signing in to YouTube. It runs WebView2 with a profile no browser shares,
/// loads only what <see cref="YouTubeSignInPolicy"/> allows, and closes once the sign-in shows in the cookies, which
/// go to <see cref="YouTubeAccount"/> through this window's <see cref="YouTubeSignInAttempt"/>. Every window has a
/// profile folder of its own, removed when the window closes, whatever came of it. Closing the window, a private
/// session and a sign-out cancel the attempt, and a cancelled attempt saves nothing. Nothing here writes a cookie,
/// an address or an error text to the log.</summary>
public sealed partial class YouTubeSignInWindow : Window
{
    private const string OnlySignInPages = "This window opens only the sign-in pages of Google and YouTube.";

    private readonly YouTubeSignInAttempt _attempt;
    private readonly DispatcherTimer _poll = new() { Interval = TimeSpan.FromSeconds(1) };
    private WebView2? _web;
    private CoreWebView2Environment? _environment;
    private bool _closed;
    private bool _ownsProfile; // WebView2 keeps its data in this attempt's folder, so the folder is ours to delete
    private bool _reading;
    private bool _seen; // the last look found a sign-in; the next one keeps it, so the hand-over to YouTube is over

    /// <summary>The viewer is signed in now. Raised once, just before the window closes.</summary>
    public event Action? SignedIn;

    public YouTubeSignInWindow(YouTubeSignInAttempt attempt)
    {
        _attempt = attempt;
        InitializeComponent();
        Title = "Sign in to YouTube";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        ResizeForDpi();
        ApplyTheme();
        App.Settings.Changed += ApplyTheme;
        _poll.Tick += OnPoll;
        _poll.Start();
        Closed += OnClosed;
        _ = StartAsync();
    }

    private async Task StartAsync()
    {
        try
        {
            if (!HasRuntime())
            {
                ShowMessage(
                    "WebView2 Runtime is not installed",
                    "The YouTube sign-in window needs Microsoft Edge WebView2 Runtime, which this computer does not have. Install it from Microsoft and open this window again. Everything else in OK Player works without it.",
                    runtimeLink: true);
                return;
            }
            var options = new CoreWebView2EnvironmentOptions
            {
                IsCustomCrashReportingEnabled = true, // no crash report with what the page held leaves the computer
                ExclusiveUserDataFolderAccess = true, // no other program shares this profile
            };
            CoreWebView2Environment environment = await CoreWebView2Environment.CreateWithOptionsAsync(
                string.Empty, _attempt.ProfileFolder, options);
            if (_closed)
                return;
            // The folder can be redirected from outside the player. Then the profile is not this window's own:
            // nothing is loaded, and the folder is not the player's to delete.
            if (!_attempt.Owns(environment.UserDataFolder))
            {
                Log.Warn("youtube sign-in window: the WebView2 data folder is not the player's");
                ShowMessage(
                    "The sign-in window could not open",
                    "WebView2 on this computer is set up to keep its data in a folder that is not OK Player's, so OK Player does not sign in with it. Everything else in OK Player works without it.",
                    runtimeLink: false);
                return;
            }
            _ownsProfile = true;
            var web = new WebView2();
            WebHost.Children.Add(web);
            _web = web;
            await web.EnsureCoreWebView2Async(environment);
            if (_closed)
                return;
            _environment = environment;
            Restrict(web.CoreWebView2);
            web.CoreWebView2.Navigate(YouTubeSignInPolicy.Start);
            MessagePanel.Visibility = Visibility.Collapsed;
        }
        catch (Exception e)
        {
            Log.Warn("youtube sign-in window: " + e.GetType().Name); // the type only
            if (!_closed)
                ShowMessage(
                    "The sign-in window could not open",
                    "WebView2 did not start. Close this window and try again. Everything else in OK Player works without it.",
                    runtimeLink: false);
        }
    }

    private static bool HasRuntime()
    {
        try { return !string.IsNullOrEmpty(CoreWebView2Environment.GetAvailableBrowserVersionString()); }
        catch (Exception) { return false; } // this is how a missing runtime answers
    }

    /// <summary>Keep the web view to the sign-in: no other pages, frames or requests, no downloads, no device
    /// permissions, nothing remembered by the browser itself, and no way for a page to talk to the player.</summary>
    private void Restrict(CoreWebView2 core)
    {
        CoreWebView2Settings settings = core.Settings;
        settings.AreDevToolsEnabled = false;
        settings.IsPasswordAutosaveEnabled = false;
        settings.IsGeneralAutofillEnabled = false;
        settings.AreHostObjectsAllowed = false;
        settings.IsWebMessageEnabled = false;
        settings.IsStatusBarEnabled = false;

        core.NavigationStarting += OnNavigationStarting;
        core.FrameNavigationStarting += OnFrameNavigationStarting;
        core.NewWindowRequested += OnNewWindowRequested;
        // Every kind of request: the page's own, and those of its frames and workers.
        core.AddWebResourceRequestedFilter(
            "*", CoreWebView2WebResourceContext.All, CoreWebView2WebResourceRequestSourceKinds.All);
        core.WebResourceRequested += OnWebResourceRequested;
        core.DownloadStarting += OnDownloadStarting;
        core.PermissionRequested += OnPermissionRequested;
    }

    private void OnNavigationStarting(CoreWebView2 sender, CoreWebView2NavigationStartingEventArgs e)
    {
        YouTubeSignInRoute route = YouTubeSignInPolicy.Page(e.Uri);
        if (route == YouTubeSignInRoute.Window)
            return;
        e.Cancel = true;
        Leave(route, e.Uri, e.IsUserInitiated);
    }

    private void OnFrameNavigationStarting(CoreWebView2 sender, CoreWebView2NavigationStartingEventArgs e)
    {
        if (!YouTubeSignInPolicy.Frame(e.Uri))
            e.Cancel = true;
    }

    private void OnNewWindowRequested(CoreWebView2 sender, CoreWebView2NewWindowRequestedEventArgs e)
    {
        e.Handled = true; // never a second window
        YouTubeSignInRoute route = YouTubeSignInPolicy.Page(e.Uri);
        if (route == YouTubeSignInRoute.Window)
            sender.Navigate(e.Uri);
        else
            Leave(route, e.Uri, e.IsUserInitiated);
    }

    private void OnWebResourceRequested(CoreWebView2 sender, CoreWebView2WebResourceRequestedEventArgs e)
    {
        if (_environment is { } environment && !YouTubeSignInPolicy.Resource(e.Request.Uri))
            e.Response = environment.CreateWebResourceResponse(null, 403, "Blocked", string.Empty);
    }

    private void OnDownloadStarting(CoreWebView2 sender, CoreWebView2DownloadStartingEventArgs e) => e.Cancel = true;

    private void OnPermissionRequested(CoreWebView2 sender, CoreWebView2PermissionRequestedEventArgs e) =>
        e.State = CoreWebView2PermissionState.Deny;

    /// <summary>An address that is not part of the sign-in. A secure link the viewer clicked opens in their own
    /// browser; a page that went there by itself, and every other kind of address, goes nowhere.</summary>
    private void Leave(YouTubeSignInRoute route, string address, bool byViewer)
    {
        if (route == YouTubeSignInRoute.Browser && byViewer)
        {
            try { Process.Start(new ProcessStartInfo(address) { UseShellExecute = true }); }
            catch (Exception) { /* no browser to open it */ }
            return;
        }
        Notice.Message = OnlySignInPages;
        Notice.IsOpen = true;
    }

    private async void OnPoll(object? sender, object e) => await LookForSignInAsync();

    private async Task LookForSignInAsync()
    {
        if (_closed || _reading)
            return;
        if (!_attempt.Live)
        {
            Close(); // a private session began, or the viewer signed out: nothing of this sign-in is kept
            return;
        }
        _reading = true;
        try
        {
            if (_web?.CoreWebView2 is not { } core || !YouTubeSignInPolicy.IsYouTubePage(core.Source))
            {
                _seen = false;
                return;
            }
            var cookies = new List<YouTubeCookie>();
            foreach (string origin in new[] { YouTubeSignInPolicy.YouTubeOrigin, YouTubeSignInPolicy.GoogleOrigin })
            {
                foreach (CoreWebView2Cookie cookie in await core.CookieManager.GetCookiesAsync(origin))
                {
                    cookies.Add(new YouTubeCookie(
                        cookie.Name, cookie.Value, cookie.Domain, cookie.Path, cookie.IsSecure, cookie.IsHttpOnly,
                        cookie.IsSession ? null : Seconds(cookie.Expires)));
                }
                if (_closed || !_attempt.Live)
                    return; // cancelled between the two reads
            }
            if (!YouTubeCookies.HasSignIn(cookies, DateTimeOffset.UtcNow.ToUnixTimeSeconds()))
            {
                _seen = false;
                return;
            }
            if (!_seen)
            {
                _seen = true; // YouTube may still be setting cookies: keep what the next look finds
                return;
            }
            // The attempt itself refuses when it was cancelled meanwhile, under the lock that writes the file.
            bool saved = await Task.Run(() => _attempt.Save(cookies));
            if (_closed)
                return;
            _poll.Stop();
            if (!saved)
            {
                if (!_attempt.Live && YouTubeSignIn.IsPrivate)
                {
                    Close();
                    return;
                }
                Notice.Severity = InfoBarSeverity.Error;
                Notice.Message = "OK Player could not save this sign-in, so you are not signed in. Close this window and try again.";
                Notice.IsOpen = true;
                return;
            }
            Action? signedIn = SignedIn;
            SignedIn = null;
            Close();
            signedIn?.Invoke();
        }
        catch (Exception e)
        {
            Log.Warn("youtube sign-in cookies: " + e.GetType().Name); // the type only
        }
        finally
        {
            _reading = false;
        }
    }

    // The projection of WebView2 has given this as seconds and as a date at different times.
    private static long? Seconds(double expires) => expires > 0 ? (long)expires : null;

    private static long? Seconds(DateTime expires) => Seconds(new DateTimeOffset(expires.ToUniversalTime()));

    private static long? Seconds(DateTimeOffset expires) =>
        expires.ToUnixTimeSeconds() is > 0 and var seconds ? seconds : null;

    private void ShowMessage(string title, string text, bool runtimeLink)
    {
        Busy.IsActive = false;
        Busy.Visibility = Visibility.Collapsed;
        MessageTitle.Text = title;
        MessageTitle.Visibility = Visibility.Visible;
        MessageText.Text = text;
        RuntimeLink.Visibility = runtimeLink ? Visibility.Visible : Visibility.Collapsed;
        CloseButton.Visibility = Visibility.Visible;
        MessagePanel.Visibility = Visibility.Visible;
    }

    private void OnCloseClick(object sender, RoutedEventArgs e) => Close();

    // Only a text that does not fit is a stop for the keyboard, which scrolls it. Otherwise the page is the first stop.
    private void OnAboutSizeChanged(object sender, SizeChangedEventArgs e) =>
        About.IsTabStop = e.NewSize.Height > About.MaxHeight;

    /// <summary>The removal of the profile of the window that closed last. The browser needs a moment to let go of it, so
    /// a player that closes with this window open waits for it a little.</summary>
    internal static Task ProfileRemoval { get; private set; } = Task.CompletedTask;

    private void OnClosed(object sender, WindowEventArgs e)
    {
        _closed = true;
        _attempt.Cancel(); // first: a save that is already on its way keeps nothing
        _poll.Stop();
        _poll.Tick -= OnPoll;
        App.Settings.Changed -= ApplyTheme;
        SignedIn = null;
        try
        {
            if (_web is { } web)
            {
                WebHost.Children.Remove(web);
                web.Close(); // ends its browser, which then lets go of the profile
            }
        }
        catch (Exception ex)
        {
            Log.Warn("youtube sign-in close: " + ex.GetType().Name);
        }
        _web = null;
        _environment = null;
        if (!_ownsProfile)
            return; // WebView2 never ran in this attempt's folder, or runs in one that is not the player's
        YouTubeSignInAttempt attempt = _attempt;
        // The sign-in is in the player's own encrypted file by now, or was not made. Either way the profile goes.
        ProfileRemoval = Task.Run(() =>
        {
            if (!attempt.RemoveProfile())
                Log.Warn("youtube sign-in profile: still in use, removed at the next start or sign-out");
        });
    }

    private void ApplyTheme() => AccentManager.ApplyTo(this);

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ResizeForDpi()
    {
        uint dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this));
        double scale = dpi > 0 ? dpi / 96.0 : 1;
        var work = Microsoft.UI.Windowing.DisplayArea.GetFromWindowId(
            AppWindow.Id, Microsoft.UI.Windowing.DisplayAreaFallback.Nearest).WorkArea;
        int width = Math.Min((int)Math.Round(560 * scale), work.Width), height = Math.Min((int)Math.Round(780 * scale), work.Height);
        // Windows chooses the place without knowing the size: the end of the sign-in page must not be below the screen.
        AppWindow.MoveAndResize(new Windows.Graphics.RectInt32(
            Math.Clamp(AppWindow.Position.X, work.X, work.X + work.Width - width),
            Math.Clamp(AppWindow.Position.Y, work.Y, work.Y + work.Height - height), width, height));
    }
}

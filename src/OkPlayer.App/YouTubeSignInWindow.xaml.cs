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
/// go to <see cref="YouTubeAccount"/>. The profile is removed when the window closes, whatever came of it. Nothing
/// here writes a cookie, an address or an error text to the log.</summary>
public sealed partial class YouTubeSignInWindow : Window
{
    private const string OnlySignInPages = "This window opens only the sign-in pages of Google and YouTube.";

    private readonly YouTubeAccount _account;
    private readonly DispatcherTimer _poll = new() { Interval = TimeSpan.FromSeconds(1) };
    private WebView2? _web;
    private CoreWebView2Environment? _environment;
    private bool _closed;
    private bool _reading;
    private bool _seen; // the last look found a sign-in; the next one keeps it, so the hand-over to YouTube is over

    /// <summary>The viewer is signed in now. Raised once, just before the window closes.</summary>
    public event Action? SignedIn;

    public YouTubeSignInWindow(YouTubeAccount account)
    {
        _account = account;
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
            // What an earlier window could not remove. A sign-in always starts from an empty profile.
            await Task.Run(() => _account.RemoveProfile(attempts: 8));
            if (_closed)
                return;
            CoreWebView2Environment environment = await CoreWebView2Environment.CreateWithOptionsAsync(
                string.Empty, _account.ProfileFolder, new CoreWebView2EnvironmentOptions());
            if (_closed)
                return;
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
        core.AddWebResourceRequestedFilter("*", CoreWebView2WebResourceContext.All);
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

    /// <summary>An address that is not part of the sign-in. A link the viewer clicked opens in their own browser;
    /// a page that went there by itself goes nowhere.</summary>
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
        if (YouTubeSignIn.IsPrivate)
        {
            Close(); // a private session began: nothing of this sign-in is kept
            return;
        }
        if (_web?.CoreWebView2 is not { } core)
            return;
        if (!YouTubeSignInPolicy.IsYouTubePage(core.Source))
        {
            _seen = false;
            return;
        }
        _reading = true;
        try
        {
            var cookies = new List<YouTubeCookie>();
            foreach (string origin in new[] { YouTubeSignInPolicy.YouTubeOrigin, YouTubeSignInPolicy.GoogleOrigin })
            {
                foreach (CoreWebView2Cookie cookie in await core.CookieManager.GetCookiesAsync(origin))
                {
                    cookies.Add(new YouTubeCookie(
                        cookie.Name, cookie.Value, cookie.Domain, cookie.Path, cookie.IsSecure, cookie.IsHttpOnly,
                        cookie.IsSession ? null : Seconds(cookie.Expires)));
                }
            }
            if (_closed || YouTubeSignIn.IsPrivate)
                return;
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
            if (!await Task.Run(() => _account.Save(cookies)) || _closed)
                return;
            _poll.Stop();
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

    private void OnClosed(object sender, WindowEventArgs e)
    {
        _closed = true;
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
        YouTubeAccount account = _account;
        // The sign-in is in the player's own encrypted file by now, or was not made. Either way the profile goes.
        _ = Task.Run(() =>
        {
            if (!account.RemoveProfile())
                Log.Warn("youtube sign-in profile: still in use, removed at the next sign-in or sign-out");
        });
    }

    private void ApplyTheme() => AccentManager.ApplyTo(this);

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ResizeForDpi()
    {
        uint dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this));
        double scale = dpi > 0 ? dpi / 96.0 : 1;
        AppWindow.Resize(new Windows.Graphics.SizeInt32((int)Math.Round(560 * scale), (int)Math.Round(780 * scale)));
    }
}

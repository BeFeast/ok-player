using System;
using System.IO;
using System.Threading.Tasks;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.App.Services;

/// <summary>The viewer's YouTube sign-in and the one window in which it is made. Used from the UI thread.</summary>
internal static class YouTubeSignIn
{
    private static YouTubeSignInWindow? _window;

    // Where the YouTube window keeps its lists.
    private static readonly string Lists =
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "OkPlayer");

    /// <summary>The saved sign-in, in the player's own folder of this Windows user. It asks the session itself
    /// whether it is private, every time the sign-in is touched.</summary>
    public static YouTubeAccount Account { get; } = new(
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "OkPlayer"),
        () => App.History.Private)
    {
        ListsFolder = Lists,
        ForgetFeed = () =>
        {
            bool gone = YouTubePage.ForgetSaved(isPrivate => new YouTubePage(Lists, isPrivate));
            if (!gone)
                Log.Warn("youtube lists: could not be cleared");
            return gone;
        },
    };

    /// <summary>A private session neither makes nor uses a sign-in.</summary>
    public static bool IsPrivate => App.History.Private;

    /// <summary>Open the sign-in window, or bring the open one to the front.</summary>
    /// <param name="signedIn">Called once when this window has signed the viewer in.</param>
    public static void Show(Action? signedIn = null)
    {
        if (_window is null)
        {
            if (Account.BeginSignIn() is not { } attempt)
                return; // a private session
            var window = new YouTubeSignInWindow(attempt);
            window.Closed += (_, _) =>
            {
                if (_window == window)
                    _window = null;
            };
            _window = window;
        }
        if (signedIn is not null)
            _window.SignedIn += signedIn;
        _window.Activate();
    }

    /// <summary>An unfinished sign-in is dropped.</summary>
    public static void CloseWindow() => _window?.Close();

    /// <summary>A private session began: at once nothing of an open sign-in window is kept, and a yt-dlp that
    /// runs with the sign-in is stopped. A lookup without the sign-in goes on.</summary>
    public static void PrivateBegan()
    {
        Account.PrivateBegan();
        CloseWindow();
    }

    /// <summary>The player closes: no yt-dlp keeps running with the sign-in, and its cookies file is gone before
    /// the player is.</summary>
    public static void Shutdown()
    {
        CloseWindow();
        Log.Step("close: the YouTube account");
        Account.Shutdown(endTools: PlayerTools.EndAll);
    }

    /// <summary>Remove the sign-in from this computer.</summary>
    public static Task<YouTubeSignOutResult> SignOutAsync()
    {
        CloseWindow(); // its browser holds the profile
        return Task.Run(() => Account.SignOut()); // waits for the runs with the sign-in and for that browser
    }
}

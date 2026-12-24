using System;
using System.IO;
using System.Threading.Tasks;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>The viewer's YouTube sign-in and the one window in which it is made. Used from the UI thread.</summary>
internal static class YouTubeSignIn
{
    private static YouTubeSignInWindow? _window;

    /// <summary>The saved sign-in, in the player's own folder of this Windows user.</summary>
    public static YouTubeAccount Account { get; } = new(Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "OkPlayer"));

    /// <summary>A private session neither makes nor uses a sign-in.</summary>
    public static bool IsPrivate => App.History.Private;

    /// <summary>Open the sign-in window, or bring the open one to the front.</summary>
    /// <param name="signedIn">Called once when this window has signed the viewer in.</param>
    public static void Show(Action? signedIn = null)
    {
        if (IsPrivate)
            return;
        if (_window is null)
        {
            var window = new YouTubeSignInWindow(Account);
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

    /// <summary>The player closes, or a private session begins: an unfinished sign-in is dropped.</summary>
    public static void CloseWindow() => _window?.Close();

    /// <summary>Remove the sign-in from this computer.</summary>
    /// <returns>False when something of it is still on disk.</returns>
    public static Task<bool> SignOutAsync()
    {
        CloseWindow(); // its browser holds the profile
        return Task.Run(Account.SignOut); // waits for that browser to let go
    }
}

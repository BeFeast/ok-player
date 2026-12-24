using System;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;

namespace OkPlayer.App;

// Settings -> Integration -> YouTube: whether the viewer is signed in, and the way out.
public sealed partial class SettingsWindow
{
    private bool _youTubeBusy;

    private void InitYouTubeAccount()
    {
        YouTubeSignIn.Account.Changed += OnYouTubeAccountChanged;
        Activated += OnYouTubeActivated; // the private session may have been switched meanwhile
        Closed += (_, _) =>
        {
            YouTubeSignIn.Account.Changed -= OnYouTubeAccountChanged;
            Activated -= OnYouTubeActivated;
        };
        ShowYouTubeAccount();
    }

    private void OnYouTubeActivated(object sender, WindowActivatedEventArgs e) => ShowYouTubeAccount();

    // Raised on the thread that saved or removed the sign-in.
    private void OnYouTubeAccountChanged() => DispatcherQueue.TryEnqueue(ShowYouTubeAccount);

    private async void ShowYouTubeAccount()
    {
        bool signedIn;
        try
        {
            signedIn = await Task.Run(() => YouTubeSignIn.Account.SignedIn); // reads and decrypts a file
        }
        catch (Exception)
        {
            signedIn = false;
        }
        if (_closed)
            return;
        bool isPrivate = YouTubeSignIn.IsPrivate;
        YouTubeAccountStatus.Text = (signedIn, isPrivate) switch
        {
            (true, false) => "Signed in.",
            (true, true) => "Signed in. This private session does not use the sign-in.",
            (false, false) => "Not signed in.",
            (false, true) => "Not signed in. A private session cannot sign in: turn Private session off first.",
        };
        YouTubeSignInButton.Content = signedIn ? "Sign in again\u2026" : "Sign in to YouTube\u2026";
        YouTubeSignInButton.IsEnabled = !isPrivate && !_youTubeBusy;
        YouTubeSignOutButton.Visibility = signedIn ? Visibility.Visible : Visibility.Collapsed;
        YouTubeSignOutButton.IsEnabled = !_youTubeBusy;
    }

    private void OnYouTubeSignIn(object sender, RoutedEventArgs e)
    {
        YouTubeAccountNote.Text = "";
        if (YouTubeSignIn.IsPrivate)
        {
            ShowYouTubeAccount();
            return;
        }
        YouTubeSignIn.Show();
    }

    private async void OnYouTubeSignOut(object sender, RoutedEventArgs e)
    {
        if (_youTubeBusy)
            return;
        _youTubeBusy = true;
        YouTubeAccountNote.Text = "";
        ShowYouTubeAccount();
        bool gone;
        try
        {
            gone = await YouTubeSignIn.SignOutAsync();
        }
        catch (Exception ex)
        {
            Log.Warn("youtube sign-out: " + ex.GetType().Name);
            gone = false;
        }
        _youTubeBusy = false;
        if (_closed)
            return;
        YouTubeAccountNote.Text = gone
            ? "Signed out. The cookies and the sign-in profile were removed from this computer."
            : "Signed out, but a file of the sign-in is still in use. Choose Sign out again in a moment.";
        ShowYouTubeAccount();
    }
}

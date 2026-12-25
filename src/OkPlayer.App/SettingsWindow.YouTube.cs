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
        OkPlayer.Core.YouTubeAccountState state;
        bool hasData, feeds;
        try
        {
            // A private session reads and decrypts nothing for this; otherwise it reads a file.
            (state, hasData, feeds) = await Task.Run(() => (YouTubeSignIn.Account.State(), YouTubeSignIn.Account.HasData,
                YouTubeSignIn.Account.FeedAccess() == OkPlayer.Core.YouTubeFeedAccess.Ready));
        }
        catch (Exception)
        {
            (state, hasData, feeds) = (OkPlayer.Core.YouTubeAccountState.LeftoverFiles, true, false);
        }
        if (_closed)
            return;
        bool signedIn = state == OkPlayer.Core.YouTubeAccountState.SignedIn;
        bool other = state is OkPlayer.Core.YouTubeAccountState.OtherPlayer
            or OkPlayer.Core.YouTubeAccountState.StorageUnavailable;
        bool isPrivate = YouTubeSignIn.IsPrivate;
        YouTubeAccountStatus.Text = state switch
        {
            OkPlayer.Core.YouTubeAccountState.SignedIn when !feeds =>
                "Signed in, only for videos that YouTube refuses otherwise. To see your subscriptions too, sign in again.",
            OkPlayer.Core.YouTubeAccountState.SignedIn => "Signed in.",
            OkPlayer.Core.YouTubeAccountState.LeftoverFiles =>
                "Not signed in. Files of an earlier sign-in are still on this computer.",
            OkPlayer.Core.YouTubeAccountState.PrivateSaved =>
                "Private session: a YouTube sign-in is not used and not read. Sign-in data is saved on this computer.",
            OkPlayer.Core.YouTubeAccountState.PrivateNothing =>
                "Private session: a YouTube sign-in is not used. To sign in, turn Private session off first.",
            OkPlayer.Core.YouTubeAccountState.OtherPlayer =>
                "Another OK Player that is already running has the YouTube sign-in. Use Settings there.",
            OkPlayer.Core.YouTubeAccountState.StorageUnavailable =>
                "The YouTube sign-in cannot be used: OK Player cannot write to its folder.",
            _ => "Not signed in.",
        };
        YouTubeSignInButton.Content = signedIn ? "Sign in again\u2026" : "Sign in to YouTube\u2026";
        YouTubeSignInButton.IsEnabled = !isPrivate && !other && !_youTubeBusy;
        // For as long as anything of a sign-in is on disk, live or not, there is something to remove.
        YouTubeSignOutButton.Content = signedIn || state == OkPlayer.Core.YouTubeAccountState.PrivateSaved
            ? "Sign out" : "Remove sign-in files";
        YouTubeSignOutButton.Visibility = !other && (signedIn || hasData) ? Visibility.Visible : Visibility.Collapsed;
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
        OkPlayer.Core.YouTubeSignOutResult? result = null;
        try
        {
            result = await YouTubeSignIn.SignOutAsync();
        }
        catch (Exception ex)
        {
            Log.Warn("youtube sign-out: " + ex.GetType().Name);
        }
        // The viewer may have signed in again while this sign-out was still under way.
        bool signedInAgain = false;
        try
        {
            signedInAgain = result is { AccountGone: true } && await Task.Run(() => YouTubeSignIn.Account.SignedIn);
        }
        catch (Exception ex)
        {
            Log.Warn("youtube sign-out: " + ex.GetType().Name);
        }
        _youTubeBusy = false;
        if (_closed)
            return;
        YouTubeAccountNote.Text = result switch
        {
            _ when signedInAgain => "", // the line above says "Signed in."
            { Complete: true } => "Signed out. The cookies and the sign-in profile were removed from this computer.",
            { AccountGone: true } =>
                "Signed out. A file of the sign-in or the saved list of your subscriptions is still in use and was not removed; choose Remove sign-in files in a moment.",
            _ => "Could not remove the saved sign-in, so you are still signed in. Choose Sign out again.",
        };
        ShowYouTubeAccount();
    }
}

using System;
using System.Threading.Tasks;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

// A video that YouTube plays only after a sign-in: offer the player's own sign-in window, and open the same video
// again once the viewer is signed in.
public sealed partial class PlayerView
{
    // The last YouTube address as the viewer gave it, with the place to start at, and the address it plays under.
    private (string Plays, string Given)? _youTubeGiven;

    private void RememberYouTubeAddress(YouTubeLink? link, string given) =>
        _youTubeGiven = link is null ? null : (link.WatchUrl, given);

    /// <summary>The private session was switched. When it begins, an open sign-in window keeps nothing and a yt-dlp
    /// that runs with the sign-in is stopped at once.</summary>
    private void YouTubeSignInPrivateChanged()
    {
        if (_history.Private)
            YouTubeSignIn.PrivateBegan();
    }

    /// <summary>The viewer signed out or in. An open YouTube window sees to itself.</summary>
    private void OnYouTubeAccountReplaced() => DispatcherQueue.TryEnqueue(_youTubeWatch.AccountReplaced);

    private async Task OfferYouTubeSignInAsync(YouTubeResolveException refusal, YouTubeLink link)
    {
        _opens.CancelLookup(); // this lookup has answered; do not wait for the dialog to say so
        _navigation.Closed();
        _loading = false;
        PageFailed(refusal.Message);
        ApplyMediaPresence();
        string refused = link.WatchUrl;
        // Open it again as it was given, so that the second in the link counts once more.
        string again = _youTubeGiven is { } given && given.Plays == refused ? given.Given : refused;
        var dialog = new ContentDialog
        {
            Title = refusal.Title,
            Content = new TextBlock { Text = refusal.Message, TextWrapping = Microsoft.UI.Xaml.TextWrapping.Wrap },
            PrimaryButtonText = "Sign in to YouTube",
            CloseButtonText = "Not now",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = XamlRoot,
            RequestedTheme = ActualTheme,
        };
        ContentDialogResult answer;
        try { answer = await dialog.ShowAsync(); }
        catch
        {
            ShowToast(refusal.Title); // another dialog is already open
            return;
        }
        if (answer != ContentDialogResult.Primary || _viewUnloaded)
            return;
        if (_history.Private)
        {
            ShowToast("A private session does not use a YouTube sign-in");
            return;
        }
        YouTubeSignIn.Show(() =>
        {
            // Only when the viewer has opened nothing else meanwhile.
            if (_viewUnloaded || _history.Private || _currentPath != refused)
                return;
            // Still the entry it was: it keeps its queue, and in one of a private session it stays out of History.
            _queueStep = _playlist?.Contains(refused) == true;
            try { OpenMedia(again); }
            finally { _queueStep = false; }
        });
    }
}

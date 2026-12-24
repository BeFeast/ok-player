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
    private async Task OfferYouTubeSignInAsync(YouTubeResolveException refusal)
    {
        _opens.CancelLookup(); // this lookup has answered; do not wait for the dialog to say so
        _navigation.Closed();
        _loading = false;
        ApplyMediaPresence();
        string? refused = _currentPath; // the address as the viewer opened it, with the place to start at
        var dialog = new ContentDialog
        {
            Title = refusal.Title,
            Content = new TextBlock { Text = refusal.Message, TextWrapping = Microsoft.UI.Xaml.TextWrapping.Wrap },
            PrimaryButtonText = "Sign in to YouTube",
            CloseButtonText = "Not now",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = XamlRoot,
        };
        ContentDialogResult answer;
        try { answer = await dialog.ShowAsync(); }
        catch
        {
            ShowToast(refusal.Title); // another dialog is already open
            return;
        }
        if (answer != ContentDialogResult.Primary || _viewUnloaded || refused is null)
            return;
        if (_history.Private)
        {
            ShowToast("A private session does not use a YouTube sign-in");
            return;
        }
        YouTubeSignIn.Show(() =>
        {
            // Only when the viewer has opened nothing else meanwhile.
            if (!_viewUnloaded && !_history.Private && _currentPath == refused)
                OpenMedia(refused);
        });
    }
}

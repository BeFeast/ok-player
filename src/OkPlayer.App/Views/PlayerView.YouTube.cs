using System;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.App.Views;

// Opening a YouTube link: OpenMedia sets up the per-file state at once, yt-dlp finds the stream in the
// background, and only then is the engine given something to load.
public sealed partial class PlayerView
{
    // yt-dlp and Deno change more often than the player; the shared core keeps newer copies of both.
    private readonly YouTubeTools _youTubeTools =
        new(AppFolder(Environment.SpecialFolder.LocalApplicationData), Log.Warn);
    private readonly YouTubeResolver _youTubeResolver;
    private YouTubeVideo? _youTubeVideo; // the video the engine was last given, or null

    private YouTubeWindow? _youTubeWindow;

    private void OnYouTubeClick(object sender, RoutedEventArgs e)
    {
        if (_youTubeWindow is null)
        {
            var window = new YouTubeWindow(AppFolder(Environment.SpecialFolder.ApplicationData), _history.Private);
            window.PlayRequested += PlayFromYouTubeWindow;
            window.Closed += (_, _) => _youTubeWindow = null;
            _youTubeWindow = window;
        }
        _youTubeWindow.Activate();
    }

    private void PlayFromYouTubeWindow(YouTubeCard card)
    {
        OpenFromHome(card.Url); // the video that is on already goes on where it is
        if (HomeLead.IsSameMedia(card.Url, _currentPath))
            Vm.Play(); // a pause carries over from what played before
    }

    /// <summary>The main window closes, and this one must not outlive it.</summary>
    internal void CloseYouTubeWindow() => _youTubeWindow?.Close();

    private static bool IsYouTube(string path) => YouTubeLink.Classify(path, out _) != YouTubeLinkKind.NotYouTube;

    /// <summary>Drop a lookup the user no longer waits for and return to the welcome screen.</summary>
    private void AbandonYouTubeOpen()
    {
        if (!_opens.LookupInFlight)
            return;
        _opens.CancelLookup();
        _navigation.Closed();
        _currentPath = null;
        _loading = false;
        ApplyMediaPresence();
    }

    /// <summary>Stop the outgoing file, so it does not keep playing behind the loading screen.</summary>
    private void StopForYouTubeOpen()
    {
        if (Video.Engine is not { } engine)
            throw new InvalidOperationException("The playback engine is not running.");
        engine.CommandAsync("stop");
    }

    private async Task PlayYouTubeAsync(YouTubeLink link)
    {
        _loadWatchdog.Stop(); // the lookup has its own deadline; the watchdog covers the engine's part
        using CancellationTokenSource open = _opens.BeginLookup();
        try
        {
            // Off the UI thread: looking for yt-dlp touches the disk, and PATH may name a dead network share.
            YouTubeVideo video = await Task.Run(() =>
            {
                _youTubeTools.Check(); // for a player that stays open for days; this lookup does not wait for it
                return _youTubeResolver.ResolveAsync(link, open.Token);
            }, open.Token);
            if (!IsCurrentOpen(open) || Video.Engine is not { } engine)
                return;
            _opens.SourceFound();
            engine.CommandAsync(YouTubeLoad.Command(video));
            _youTubeVideo = video;
            _loadWatchdog.Start();
        }
        catch (OperationCanceledException) { /* superseded, closed or shutting down */ }
        catch (YouTubeResolveException ex)
        {
            Log.Step(YouTubeErrors.LogLine(ex));
            if (IsCurrentOpen(open))
                await FailYouTubeOpenAsync(ex.Title, ex.Message);
        }
        catch (Exception ex)
        {
            Log.Step(YouTubeErrors.LogLine(ex));
            if (IsCurrentOpen(open))
                await FailYouTubeOpenAsync(YouTubeErrors.Title(YouTubeErrorKind.Failed), YouTubeErrors.Message(YouTubeErrorKind.Failed));
        }
        finally
        {
            _opens.EndLookup(open);
        }
    }

    private bool IsCurrentOpen(CancellationTokenSource open) => !_viewUnloaded && _opens.IsCurrent(open);

    private async Task FailYouTubeOpenAsync(string title, string message)
    {
        _opens.CancelLookup(); // this lookup has answered; do not wait for the dialog to say so
        _navigation.Closed();
        _loading = false;
        ApplyMediaPresence();
        await ShowProblemAsync(title, message);
    }

    /// <summary>Say why something did not open, for as long as the user needs to read it.</summary>
    private async Task ShowProblemAsync(string title, string message)
    {
        var dialog = new ContentDialog
        {
            Title = title,
            Content = new TextBlock { Text = message, TextWrapping = Microsoft.UI.Xaml.TextWrapping.Wrap },
            CloseButtonText = "Close",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };
        try { await dialog.ShowAsync(); }
        catch { ShowToast(title); } // another dialog is already open
    }
}

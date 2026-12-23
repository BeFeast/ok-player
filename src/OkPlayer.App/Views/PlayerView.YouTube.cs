using System;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

// Opening a YouTube link: OpenMedia sets up the per-file state at once, yt-dlp finds the stream in the
// background, and only then is the engine given something to load.
public sealed partial class PlayerView
{
    private readonly YouTubeResolver _youTubeResolver = new();
    private CancellationTokenSource? _youTubeOpen; // the lookup in flight, or null
    private YouTubeVideo? _youTubeVideo;           // the video the engine was last given, or null

    private static bool IsYouTube(string path) => YouTubeLink.Classify(path, out _) != YouTubeLinkKind.NotYouTube;

    private void CancelYouTubeOpen()
    {
        _youTubeOpen?.Cancel();
        _youTubeOpen = null;
    }

    /// <summary>Drop a lookup the user no longer waits for and return to the welcome screen.</summary>
    private void AbandonYouTubeOpen()
    {
        if (_youTubeOpen is null)
            return;
        CancelYouTubeOpen();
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

    private async Task PlayYouTubeAsync(YouTubeLink link, int generation)
    {
        _loadWatchdog.Stop(); // the lookup has its own deadline; the watchdog covers the engine's part
        using var open = new CancellationTokenSource();
        _youTubeOpen = open;
        try
        {
            // Off the UI thread: looking for yt-dlp touches the disk, and PATH may name a dead network share.
            YouTubeVideo video = await Task.Run(() => _youTubeResolver.ResolveAsync(link, open.Token), open.Token);
            if (!IsCurrentOpen(open, generation) || Video.Engine is not { } engine)
                return;
            engine.CommandAsync(YouTubeLoad.Command(video));
            _youTubeVideo = video;
            _loadWatchdog.Start();
        }
        catch (OperationCanceledException) { /* superseded, closed or shutting down */ }
        catch (YouTubeResolveException ex)
        {
            Log.Step($"youtube open failed: {ex.Kind} {ex.LogDetail}");
            if (IsCurrentOpen(open, generation))
                await FailYouTubeOpenAsync(ex.Title, ex.Message);
        }
        catch (Exception ex)
        {
            // Only the type: an engine error message quotes the whole command with its signed addresses.
            Log.Step("youtube open failed: " + ex.GetType().Name);
            if (IsCurrentOpen(open, generation))
                await FailYouTubeOpenAsync(YouTubeErrors.Title(YouTubeErrorKind.Failed), YouTubeErrors.Message(YouTubeErrorKind.Failed));
        }
        finally
        {
            if (ReferenceEquals(_youTubeOpen, open))
                _youTubeOpen = null;
        }
    }

    private bool IsCurrentOpen(CancellationTokenSource open, int generation)
        => !_viewUnloaded && ReferenceEquals(_youTubeOpen, open) && generation == _openGeneration;

    private async Task FailYouTubeOpenAsync(string title, string message)
    {
        _youTubeOpen = null;
        _loading = false;
        ApplyMediaPresence();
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

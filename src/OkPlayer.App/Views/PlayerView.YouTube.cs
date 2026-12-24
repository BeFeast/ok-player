using System;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation.Peers;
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
    private readonly YouTubePlaylistOpener _youTubePlaylists;
    private (int? Subtitle, int? Audio) _playlistTracks; // what a launch named together with the playlist
    private YouTubeVideo? _youTubeVideo; // the video the engine was last given, or null

    private YouTubeWindow? _youTubeWindow;

    private void OnYouTubeClick(object sender, RoutedEventArgs e)
    {
        if (_youTubeWindow is null)
        {
            var window = new YouTubeWindow(AppFolder(Environment.SpecialFolder.ApplicationData), _history.Private);
            window.PlayRequested += PlayFromYouTubeWindow;
            window.PlaylistRequested += page => OpenMedia(page);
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
    internal void CloseYouTubeWindow()
    {
        _youTubeWindow?.Close();
        YouTubeSignIn.Shutdown(); // no yt-dlp outlives the player with the sign-in
    }

    /// <summary>How long closing the player may wait for the mark of the video in the YouTube lists.</summary>
    private static readonly TimeSpan YouTubeWatchLimit = TimeSpan.FromSeconds(1);

    private readonly YouTubeWatch _youTubeWatch =
        new(() => new YouTubePage(AppFolder(Environment.SpecialFolder.ApplicationData), privateSession: false));
    private readonly YouTubePosters _youTubePosters = new();

    /// <summary>Whether History keeps the place in what plays, which is so for every file but not for every video on
    /// YouTube. Also tells the YouTube lists how far the video is.</summary>
    /// <param name="title">The name of a video. A file is named after itself.</param>
    private bool KeepsPlace(string path, out string? title)
    {
        title = null;
        if (!IsYouTube(path))
            return true;
        if (_youTubeVideo is not { CanResume: true } video || video.WatchUrl != path)
            return false;
        title = video.Title;
        if (_history.Records(path))
            _youTubeWatch.Report(_youTubeWindow?.Browser, path, _reachedEnd ? Vm.Duration : Vm.Position, Vm.Duration, _reachedEnd);
        return true;
    }

    /// <summary>The second a link asks to start at. Without the shared core the video opens as if there were none.</summary>
    private static double? StartOf(string link)
    {
        try { return UrlStart.Of(link.Trim()); }
        catch (Exception e) when (e is OkpCoreException or ArgumentException) { return null; }
    }

    /// <summary>Give the videos on Home their pictures. A private session asks YouTube for none.</summary>
    private async Task FetchYouTubePostersAsync(string folder)
    {
        foreach (var entry in Recents.Where(entry => entry.Poster is null && IsYouTube(entry.Path)).ToList())
        {
            if (_history.Private || _viewUnloaded)
                return;
            string poster = Path.Combine(folder, PosterFiles.NameFor(entry.Path) + ".jpg");
            if (!await _youTubePosters.SaveAsync(entry.Path, poster))
                continue; // no picture now
            _history.SetPoster(entry.Path, poster);
            if (_history.Get(entry.Path) is null)
                continue; // the entry was removed meanwhile, and the picture with it
            // Home may have listed its items again while the picture came.
            DispatcherQueue.TryEnqueue(() =>
                (Recents.FirstOrDefault(shown => shown.Path == entry.Path) ?? entry).Poster = PosterImage.Load(poster));
        }
    }

    private static bool IsYouTube(string path) => YouTubeLink.Classify(path, out _) != YouTubeLinkKind.NotYouTube;

    /// <summary>Drop a lookup the user no longer waits for and return to the welcome screen.</summary>
    private void AbandonYouTubeOpen()
    {
        _youTubePlaylists.Cancel();
        if (!_opens.LookupInFlight)
            return;
        _opens.CancelLookup();
        _navigation.Closed();
        _currentPath = null;
        _history.Closed();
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
                // Asked again at every step: a private session that begins meanwhile never uses the YouTube sign-in.
                return _youTubeResolver.ResolveAsync(link, () => _history.Private, open.Token);
            }, open.Token);
            if (!IsCurrentOpen(open) || Video.Engine is not { } engine)
                return;
            _opens.SourceFound();
            _youTubePlaylists.Found();
            engine.CommandAsync(YouTubeLoad.Command(video));
            _youTubeVideo = video;
            if (!video.CanResume)
                _resume.Clear(); // the place belongs to another video, or to none
            _loadWatchdog.Start();
        }
        catch (OperationCanceledException) { /* superseded, closed or shutting down */ }
        catch (YouTubeResolveException ex)
        {
            Log.Step(YouTubeErrors.LogLine(ex));
            if (!IsCurrentOpen(open))
                return;
            if (_youTubePlaylists.NextStart(_playlist, link.WatchUrl, ex.Kind) is { } next)
                OpenFromPlaylist(next, _resume.Exact);
            else if (ex.Offer == YouTubeSignInOffer.Offered)
                await OfferYouTubeSignInAsync(ex, link);
            else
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

    /// <summary>The title of an entry whose address does not name it: from Jellyfin, a saved playlist or one of YouTube.
    /// Null for every other.</summary>
    private string? TitleOf(string path) =>
        _jellyfinQueue.TitleOf(path) ?? _playlistTitles.GetValueOrDefault(path) ?? _youTubePlaylists.TitleOf(path);

    /// <summary>Read a playlist and open it as the queue. Until then, and when it cannot be read, what plays goes
    /// on.</summary>
    /// <param name="startAt">The second a launch names, for the first video.</param>
    private async Task OpenYouTubePlaylistAsync(string page, double? startAt)
    {
        // As a dropped folder: this wins over what was chosen before, and whatever is chosen meanwhile wins over it.
        _queueResume.Cancel();
        _opens.NextGeneration();
        int chosen = ++_chosenOpens, switches = _queueResume.PrivateSwitches;
        _playlistTracks = default;
        Task<YouTubePlaylistAnswer?> reading = _youTubePlaylists.ReadAsync(
            page, () => _viewUnloaded || chosen != _chosenOpens, () => _repeat);
        ShowPlaylistBar();
        YouTubePlaylistAnswer? answer = await reading;
        if (_viewUnloaded)
            return;
        ShowPlaylistBar();
        if (answer?.Problem is { } problem)
        {
            Log.Step(answer.LogLine ?? "youtube playlist failed");
            await ShowProblemAsync(problem.Title, problem.Message);
        }
        if (answer?.Queue is not { Current: { } first } queue)
            return;
        // A song in front is parked with its queue.
        OpenMedia(first, lane: MediaLane.Video, startAt: startAt);
        if (_currentPath != first)
            return; // it did not open, and the viewer has been told
        _shuffle = false; // a playlist has an order
        _playlist = queue;
        _youTubePlaylists.Started(queue);
        _queueResume.QueueOpened(_history.Private);
        _queueResume.OpenedSince(switches);
        RebuildUpNext();
        ApplyLaunchTracks(_playlistTracks.Subtitle, _playlistTracks.Audio);
        Vm.Play();
        if (answer.Notice is { } notice)
            ShowToast(notice, TimeSpan.FromSeconds(7)); // more to read than usual
    }

    /// <summary>Show that a playlist is being read, with a way to stop it.</summary>
    private void ShowPlaylistBar()
    {
        bool reading = _youTubePlaylists.Reading;
        PlaylistBar.Visibility = VisIf(reading);
        PlaylistRing.IsActive = reading;
        if (reading)
            FrameworkElementAutomationPeer.CreatePeerForElement(PlaylistBarText)
                ?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    private void OnPlaylistCancelClick(object sender, RoutedEventArgs e) => _youTubePlaylists.Cancel();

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

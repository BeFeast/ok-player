using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Mpv;

namespace OkPlayer.App.Views;

/// <summary>Jellyfin: the account, its window, and playing what the viewer picks there.</summary>
public sealed partial class PlayerView
{
    private MpvContext? _jellyfinEngine; // the engine that has the okpjellyfin:// protocol

    /// <summary>
    /// Whether the engine can open the <c>okpjellyfin://</c> location a Play request returns. Its bytes come from
    /// the shared core through a libmpv stream protocol, which the first question adds to the engine. False
    /// without an engine, or with an okp-ffi that is missing or too old: then no stream is asked for.
    /// </summary>
    private bool EngineOpensJellyfin()
    {
        if (Video.Engine is not { } engine)
            return false;
        if (engine == _jellyfinEngine)
            return true;
        string? problem = null;
        if (!engine.AddStreamProtocol((mpv, add) => JellyfinStreamProtocol.TryAdd(mpv, add, out problem)))
        {
            Log.Warn($"jellyfin: the engine cannot play streams ({problem ?? "it is closed"})");
            return false;
        }
        _jellyfinEngine = engine;
        return true;
    }

    // The account outlives its window: closing the session would stop what is playing from it.
    private JellyfinService? _jellyfin;
    private JellyfinWindow? _jellyfinWindow;

    /// <summary>How long closing the player may wait for the last place in a film, as on macOS.</summary>
    private static readonly TimeSpan JellyfinCloseLimit = TimeSpan.FromSeconds(4);

    private JellyfinService Jellyfin => _jellyfin ??= NewJellyfin();

    private JellyfinService NewJellyfin()
    {
        var jellyfin = new JellyfinService(
            () => new CoreJellyfinTransport(),
            NewJellyfinSessionFile(),
            () => _history.Private, Log.Step,
            new JellyfinHistoryPlace( // next to history.json
                AppFolder(Environment.SpecialFolder.ApplicationData), () => App.Settings.SavedRetentionDays))
        {
            PlaylistInUse = () => _queueReturn.InUse, // it looks at songs too
            FromPrivate = _history.IsPrivate,
        };
        jellyfin.Refused += OnJellyfinRefused;
        return jellyfin;
    }

    /// <summary>The server refuses a library, or a folder of one: its songs leave the queues, and nothing else does. When one of
    /// them plays, the queue goes on with what is not from there. Where it may not, it stays and waits for Play.</summary>
    private void OnJellyfinRefused(IReadOnlyCollection<string> songs)
    {
        if (_viewUnloaded || songs.Count == 0)
            return;
        var gone = songs.ToHashSet();
        bool parked = _lanes.Withdraw(gone, WaitingName, _history.IsFromPrivate);
        _queueReturn.Withdraw(gone);
        var (then, next) = RefusedSongs.TakeOut(_playlist, gone, _currentPath, MediaActive && !Vm.IsPaused, _autoAdvance);
        switch (then)
        {
            case AfterRefusal.GoesOn:
                OpenNext(next!);
                break;
            case AfterRefusal.Waits:
                ShowQueueWaiting(next!);
                break;
            case AfterRefusal.Closes:
                Unload();
                ApplyMediaPresence(); // a song that was still loading says nothing by itself
                _queueReturn.Settle();
                break;
        }
        RebuildUpNext();
        if (parked)
            ApplyPage(); // the way back leads elsewhere now
        if (parked || then != AfterRefusal.Stays)
            ShowToast("Your Jellyfin account cannot open this album any more", TimeSpan.FromSeconds(7));
    }

    /// <summary>The queue goes on with the next entry that is none of these, unless the viewer has turned that off.</summary>
    private void GoOnWithout(IReadOnlySet<string> gone)
    {
        if (_autoAdvance && _playlist?.NextWithout(gone) is { } next)
            OpenNext(next); // the engine pauses at the end by itself
    }

    private void OpenNext(string next) => _opens.Open(movesOn: true, () => PlayFromPlaylist(next, keepPage: true));

    /// <summary>What plays has stopped before its end. When the account or its policy has changed, the core reads no more of it,
    /// and it would stand there without a word.</summary>
    private void OnStoppedShort()
    {
        if (!_jellyfinQueue.Ended(_currentPath))
            return;
        var gone = (_playlist?.Items ?? []).Where(_jellyfinQueue.Ended).Append(_currentPath!).ToHashSet();
        GoOnWithout(gone);
        ShowToast("This title stopped: the Jellyfin account or the private session has changed. Open it again to go on",
            TimeSpan.FromSeconds(7));
    }

    private static JellyfinSessionFile NewJellyfinSessionFile() =>
        new(AppFolder(Environment.SpecialFolder.LocalApplicationData));

    private static string AppFolder(Environment.SpecialFolder folder) =>
        Path.Combine(Environment.GetFolderPath(folder), "OkPlayer");

    private void OnJellyfinClick(object sender, RoutedEventArgs e)
    {
        if (_jellyfinWindow is null)
        {
            var window = new JellyfinWindow(Jellyfin, EngineOpensJellyfin, JellyfinNotOpenedNotice);
            window.Choosing += () =>
            {
                _queueReturn.Choosing();
                (_jellyfinChoice, _jellyfinSwitches) = (Choose(), _queueResume.PrivateSwitches); // the latest choice wins
            };
            window.PlayRequested += playback =>
            {
                if (JellyfinChoiceHolds)
                    PlayJellyfin(playback);
            };
            window.MusicRequested += PlayJellyfinMusic;
            window.Closed += (_, _) => _jellyfinWindow = null;
            _jellyfinWindow = window;
        }
        _jellyfinWindow.Activate();
    }

    private readonly JellyfinQueue _jellyfinQueue;

    private int _jellyfinChoice;   // the number of what was last chosen in the window
    private int _jellyfinSwitches; // of the private session by then

    /// <summary>What was chosen in the window has not been overtaken by something opened since.</summary>
    private bool JellyfinChoiceHolds => !_viewUnloaded && _jellyfinChoice == _opens.Choice;

    /// <summary>Play the songs in the order of the server, in the music queue. A film waits with its own.</summary>
    private void PlayJellyfinMusic(JellyfinMusic music)
    {
        if (!JellyfinChoiceHolds)
            return;
        _jellyfinQueue.Remember(music); // before the queue shows them
        string first = music.First.Stream;
        _queueReturn.OpensAcross(_jellyfinSwitches);
        OpenMedia(first, lane: MediaLane.Music);
        if (_currentPath != first)
            return; // it did not open, and the viewer has been told
        Vm.ApplyNfoTitle(music.First.Title);
        _shuffle = false; // an album has an order
        _playlist = music.ToPlaylist();
        _playlist.Repeat = _repeat;
        _queueReturn.QueueOpened(_lanes.Active);
        OpenedSince(_jellyfinSwitches);
        RebuildUpNext();
        Vm.Play();
    }

    private void PlayJellyfin(JellyfinPlayback playback) => PlayJellyfin(playback, keepPage: false);

    private void PlayJellyfin(JellyfinPlayback playback, bool keepPage)
    {
        _jellyfinQueue.Remember(playback); // before the queue shows it
        if (keepPage)
            OpenFromPlaylist(playback.Stream);
        else
            OpenMedia(playback.Stream);
        if (_currentPath != playback.Stream)
            return; // it did not open, and the viewer has been told
        Vm.ApplyNfoTitle(playback.Title);
        if (playback.Start > 0 && App.Settings.Current.ResumePlayback)
            _resume.Exact = playback.Start; // the core has decided: no second opinion near the start or the end
        _queueResume.OpenedFilm(playback.Stream);
        _jellyfin?.Watch(playback);
        Vm.Play(); // a pause, also the one at the end of the title before, carries over into the next one
    }

    // The shared core knows the edition only once its reader is open. A late answer,
    // even for the same address, must never attach to the next open.
    private async Task LoadJellyfinSubtitlesAsync(string location, int open, JellyfinSubtitleTrack? chosen = null)
    {
        var files = Vm.ServerTexts;
        bool Current() => !_viewUnloaded && Vm.HasMedia && _opens.Current == open && _currentPath == location;
        try
        {
            if (chosen is null)
            {
                var tracks = await Task.Run(() => JellyfinMedia.SubtitleTracks(location));
                if (tracks is null || !Current())
                    return;
                files.Tracks = tracks;
                Vm.ShowServerRows();
            }
            foreach (var track in files.Tracks)
            {
                if (!Current())
                    return;
                if (chosen is not null && track.Key != chosen.Key)
                    continue;
                if (_history.Private && files.Reuse(track) is { } kept)
                {
                    Vm.AddServerSubtitle(kept, track);
                    continue;
                }
                if (!files.Request(track, _history.Private, byHand: chosen is not null))
                    continue;
                string? text = await Task.Run(() => JellyfinMedia.SubtitleAsWritten(location, track.Index));
                if (!Current())
                    return;
                if (!string.IsNullOrEmpty(text))
                    Vm.AddServerSubtitle(text, track);
                else
                    files.Failed(track.Key);
            }
        }
        catch (OkpCoreException) { } // optional tracks must not interrupt the film
        catch (EntryPointNotFoundException) { } // older shared library
    }

    private bool ChooseServerSubtitle(TrackInfo row, bool second)
    {
        var file = Vm.ServerTexts.Tracks.FirstOrDefault(track => track.Key == row.File);
        Vm.ServerTexts.Choose(row.Id < 0 ? file?.Key : null, second);
        if (row.Id >= 0)
            return false;
        if (file is not null && _currentPath is { } location)
            _ = LoadJellyfinSubtitlesAsync(location, _opens.Current, file);
        return true;
    }

    /// <summary>Open a title of the queue again. What plays now goes on until the server has answered, and when it
    /// says no, the queue stays and the viewer is told why.</summary>
    private async Task ReopenJellyfinAsync(string location, bool keepPage)
    {
        if (_jellyfinQueue.Opening == location)
            return; // on its way
        if (_queueReturn.Knows(location))
        {
            if (!keepPage)
                Choose();
            _queueReturn.Open(location, keepPage, automatic: _opens.MovesOn);
            return;
        }
        string title = UpNext.TitleOf(location);
        int chosen = keepPage ? _opens.Choice : Choose(), open = _openGeneration;
        if (_jellyfin?.OpensAgain(location) != true) // else there is nothing to wait for
            ShowToast($"Opening \u201C{title}\u201D\u2026");
        var (playback, problem) = await _jellyfinQueue.ReopenAsync(location, () => _playlist);
        if (_viewUnloaded || chosen != _opens.Choice || open != _openGeneration)
            return; // something else was opened meanwhile
        if (playback is not null)
            PlayJellyfin(playback, keepPage);
        else if (problem is not null)
            await ShowProblemAsync($"Couldn't open \u201C{title}\u201D", problem);
    }

    /// <summary>Play a film chosen in the In Focus panel, as the Jellyfin window would. What plays now goes on until
    /// the server has answered.</summary>
    private async Task OpenJellyfinFilmAsync(JellyfinVideo film)
    {
        _queueReturn.Choosing(); // else the queue of the last session would come over it
        int chosen = Choose(); // the next song of what plays is no later choice
        ShowToast($"Opening \u201C{film.Title}\u201D\u2026");
        var (playback, problem) = await _jellyfinQueue.OpenAsync(
            film, versions => JellyfinVersionDialog.PickAsync(film.Title, versions, XamlRoot, ActualTheme));
        if (_viewUnloaded || chosen != _opens.Choice)
            return; // something else was opened meanwhile
        if (playback is not null)
            PlayJellyfin(playback);
        else if (problem is not null)
            await ShowProblemAsync($"Couldn't open \u201C{film.Title}\u201D", problem);
    }

    private void OnHistoryCleared() // on the UI thread: Settings asks for it
    {
        _queueResume.HistoryCleared();
        _lanes.Withhold();
        string[] films = _queueReturn.HistoryCleared(_lanes.Parked);
        ForgetPageStart();
        _ = Jellyfin.ClearViewingAsync(films).ContinueWith(
            task => Log.Warn($"jellyfin: the places were not deleted ({task.Exception!.InnerException!.GetType().Name})"),
            TaskContinuationOptions.OnlyOnFaulted);
        _jellyfinShelf?.Clear();
        ClearYouTubeWatched();
    }

    /// <summary>Something for the account to do that nobody waits for. It keeps its own notice for the window.</summary>
    private async Task RunJellyfinAsync(Func<JellyfinService, Task> action)
    {
        if (_jellyfin is not { } jellyfin)
            return;
        try
        {
            await action(jellyfin);
        }
        catch (OperationCanceledException)
        {
            // Something newer took over.
        }
        catch (JellyfinException e)
        {
            Log.Warn($"jellyfin: {e.Kind}");
        }
    }

    private void CloseJellyfin()
    {
        CloseJellyfinShelf();
        _jellyfinWindow?.Close();
        _jellyfin?.Shutdown(JellyfinCloseLimit);
        _jellyfin = null;
    }
}

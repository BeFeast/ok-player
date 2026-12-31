using System;
using System.Collections.Generic;
using System.Linq;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.Views;

/// <summary>Up Next across a restart of the player: the queue in front when the window closes comes back paused in
/// the next start that opens nothing else.</summary>
public sealed partial class PlayerView : IQueueReturnPlayer
{
    /// <summary>How long closing the player may wait for the queue: its media may be on a drive that sleeps.</summary>
    private static readonly TimeSpan QueueSaveLimit = TimeSpan.FromSeconds(1.5);

    private readonly QueueResume _queueResume = new(AppFolder(Environment.SpecialFolder.ApplicationData), Log.Warn);
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _queueTimer;
    private readonly JellyfinQueueReturn _queueReturn;
    private bool _queueSaveStarted;
    private bool _queueSaveFinished;
    private bool _openingPage;  // OpenMedia opens the YouTube video that waited
    private bool _awaitingPlay; // the queue came back, and nothing has played since

    /// <summary>The process started; <paramref name="named"/> when its command line named something to open.</summary>
    internal void BeginQueueResume(bool named) =>
        _queueResume.Launch(named, _history.Private, App.Settings.Current.ResumePlayback);

    /// <summary>The engine is up. The saved queue is read in the background; show it when it is there.</summary>
    private void AwaitSavedQueue()
    {
        _queueResume.PlayerReady();
        if (!_queueResume.Reading)
            return;
        _queueTimer = DispatcherQueue.CreateTimer();
        _queueTimer.Interval = TimeSpan.FromMilliseconds(50);
        _queueTimer.IsRepeating = true;
        _queueTimer.Tick += (timer, _) =>
        {
            ResumedQueue? queue = _viewUnloaded ? null : _queueResume.Take();
            if (_viewUnloaded || !_queueResume.Reading)
                timer.Stop();
            if (queue is not null)
                ShowSavedQueue(queue);
        };
        _queueTimer.Start();
    }

    private void PreparePrivateSwitch(bool entering)
    {
        if (entering)
        {
            if (MediaActive && _currentPath is { } path)
            {
                if (_lanes.Active == MediaLane.Video && _history.PreparePrivateLocal(path))
                    SaveProgress();
                _queueResume.HoldLocal(new FrontQueue(_playlist, path,
                    _history.KeptPlace ?? ((IQueueReturnPlayer)this).Place ?? _resume.Remembered, _autoAdvance, _lanes.Active),
                    App.Settings.Current.ResumePlayback);
            }
            return;
        }
        if (!_queueResume.ReturnsLocal)
            return;
        // Stop pending choices as well, before changing who owns the next open.
        Choose();
        _queueReturn.Leave(parks: false);
        if (_currentPath is not null || MediaActive)
            Unload();
        _lanes.DropGuest();
    }

    private void ShowSavedQueue(ResumedQueue queue, bool fromPrivate = false)
    {
        if (queue.Playlist.Current is not { } current || MediaActive || _history.Private
            || (!fromPrivate && !App.Settings.Current.ResumePlayback))
            return;
        if (queue.Waits)
        {
            ShowWaitingQueue(queue, current);
            return;
        }
        _awaitingPlay = false; // OpenMedia would end a previous restore pause
        Vm.Pause(); // the engine takes commands in order: before the file is there, so that it never starts
        OpenMedia(current, fromStart: true, queue.Lane); // from the place in the queue, not the one in History
        if (_currentPath != current)
        {
            Vm.Play(); // it did not open, and the viewer has been told
            return;
        }
        _awaitingPlay = true;
        if (queue.Position > 0)
            _resume.Exact = queue.Position;
        // In place of the list of the file's folder that OpenMedia made.
        _playlist = queue.Playlist;
        (_repeat, _shuffle, _autoAdvance) = (_playlist.Repeat, _playlist.Shuffle, queue.AutoAdvance);
        _queueReturn.CameBack(queue); // it may have Jellyfin titles further on
        RebuildUpNext();
    }

    private void RestorePublicLocalQueue(ResumedQueue queue)
    {
        _playlist = queue.Playlist;
        (_repeat, _shuffle, _autoAdvance) = (_playlist.Repeat, _playlist.Shuffle, queue.AutoAdvance);
        _privateQueues.Opened();
        RebuildUpNext();
    }

    /// <summary>The player was closed in a Jellyfin title, which opens nothing before its account is there, or in a YouTube
    /// video, which opens when the viewer presses Play: Home says what it waits for, and Up Next has the queue.</summary>
    private void ShowWaitingQueue(ResumedQueue queue, string current)
    {
        _lanes.Open(queue.Lane, inQueue: false, front: null);
        _playlist = queue.Playlist;
        (_repeat, _shuffle, _autoAdvance) = (_playlist.Repeat, _playlist.Shuffle, queue.AutoAdvance);
        _currentPath = current;
        _queueReturn.CameBack(queue);
        RebuildUpNext();
        ApplyMediaPresence();
        MediaControlPlaylistChanged?.Invoke(this, EventArgs.Empty); // the Play key of the system works too
    }

    /// <summary>The queue in front as it is parked while its title has not opened.</summary>
    private ParkedLane WaitingLane(WaitingTitle waiting) => new(_lanes.Active, waiting.Row, _playlist)
    {
        Position = waiting.Position,
        Paused = true,
        AwaitingPlay = true,
        NotOpened = true,
        Repeat = _repeat,
        Shuffle = _shuffle,
        Title = WaitingName(waiting.Row),
        Look = _queueReturn.LeftOf(waiting.Row)?.Look,
        ByHand = _queueReturn.LeftOf(waiting.Row)?.ByHand,
        Withheld = _queueResume.Withheld,
        Guest = _queueResume.Guest,
    };

    /// <summary>After a start only History knows what a YouTube video is called.</summary>
    private string WaitingName(string row) => TitleOf(row) ?? _history.VideoLabel(row) ?? DisplayNameFor(row);

    /// <summary>Bring back a parked queue whose title still waits for its account. The song in front is parked.</summary>
    /// <param name="chosen">As for <see cref="ReturnToParkedAsync"/>.</param>
    private void BringBackWaiting(ParkedLane parked, string row, bool chosen)
    {
        ParkedLane? front = FrontLane();
        Unload();
        _lanes.Return(front);
        _playlist = parked.Queue;
        (_repeat, _shuffle) = (parked.Repeat, parked.Shuffle);
        _currentPath = row;
        _queueResume.QueueReturned(parked.Withheld, parked.Guest);
        bool released = chosen && ChosenWaiting(row);
        _queueReturn.Returned(row, _queueReturn.PlaceOf(parked) ?? 0, new(parked.Look, parked.ByHand));
        if (released && _queueReturn.Waits(row))
            _queueReturn.Open(row); // it begins anew, which what only comes back does not
        RebuildUpNext();
        ApplyMediaPresence();
        Focus(FocusState.Programmatic); // the button that was pressed is gone
    }

    /// <summary>What the title in front waits for, on Home and in History. Its Up Next button follows the queue: see
    /// <see cref="RebuildUpNext"/>.</summary>
    /// <returns>Whether the bar is shown.</returns>
    private bool ShowWaitingBar(bool onPage)
    {
        WaitingTitle? waiting = onPage ? _queueReturn.Front : null;
        bool stopped = waiting is null && onPage && QueueWaits;
        WaitingBar.Visibility = VisIf(waiting is not null || stopped);
        if (stopped)
        {
            WaitingHeading.Text = "The queue has stopped";
            (WaitingReason.Text, WaitingButtonText.Text) = (ParkedLane.DisplayTitle(WaitingName(_currentPath!)), "Play");
            WaitingTime.Text = string.Empty;
            return true;
        }
        if (waiting is null)
            return false;
        bool untried = waiting is { IsPage: true, Reason: "" }; // nothing went wrong: it waits for Play
        WaitingHeading.Text = waiting.IsPage ? "You stopped in a YouTube video" : "You stopped in a Jellyfin title";
        WaitingReason.Text = untried ? WaitingName(waiting.Row) : waiting.Reason;
        WaitingButtonText.Text = untried ? "Play" : "Retry";
        WaitingTime.Text = FormatPreviewTime(waiting.Position);
        return true;
    }

    private void OnWaitingRetryClick(object sender, RoutedEventArgs e) => RetryWaiting();

    private void RetryWaiting()
    {
        if (_queueReturn.Front is not { } waiting)
        {
            if (QueueWaits)
                PlayFromPlaylist(_currentPath!, keepPage: false);
            return;
        }
        Choose();
        _queueReturn.Open(waiting.Row);
    }

    /// <summary>The YouTube video of the last start is in front and waits for Play, or a queue that has stopped.</summary>
    internal bool WaitsForPlay => _queueReturn.Front is { } front ? front.IsPage : QueueWaits;

    /// <summary>The same with its name, for the panel of the system.</summary>
    internal (string Path, string Title)? WaitingForPlay =>
        WaitsForPlay && _currentPath is { } row ? (row, ParkedLane.DisplayTitle(WaitingName(row))) : null;

    private string? _stoppedAt;

    /// <summary>The queue in front lost what was open in it, and stands at an entry that opens when the viewer presses
    /// Play.</summary>
    private bool QueueWaits => _stoppedAt is { } row && row == _currentPath && !MediaActive;

    /// <summary>Close what is loaded. The queue stays, at this entry.</summary>
    private void ShowQueueWaiting(string row)
    {
        _stoppedAt = row;
        _queueResume.StopsAt(_history, row);
        ((IQueueReturnPlayer)this).ShowWaiting(row);
        MediaControlPlaylistChanged?.Invoke(this, EventArgs.Empty); // the Play key of the system works too
    }

    /// <summary>The play button, its key and the like: with nothing loaded they start the video that waits.</summary>
    private void PlayOrPause()
    {
        if (WaitsForPlay)
            RetryWaiting();
        else
            Vm.TogglePlay();
    }

    /// <summary>What was opening failed. When it is the video of the last start, the bar says why. Call it once nothing loads
    /// any more: the Play key of the system comes back with it.</summary>
    private void PageFailed(string reason)
    {
        if (_currentPath is { } path)
            _queueReturn.PageFailed(path, reason);
        _queueReturn.Settle();
    }

    /// <summary>The video that waited starts at its beginning now, also when it is looked up already.</summary>
    private void ForgetPageStart()
    {
        if (_queueReturn.IsPage(_currentPath))
            _resume.Clear();
    }

    HandTracks IQueueReturnPlayer.DropSession(HandTracks? before) => _filmTracks.DropSession(before);

    void IQueueReturnPlayer.PlayPage(string page, double position)
    {
        _openingPage = true;
        try { OpenMedia(page, fromStart: true, startAt: position > 0 ? position : null); }
        finally { _openingPage = false; }
        Vm.Play(); // a pause from before carries over
    }

    /// <summary>The playhead moved. While the title is still to go to its place, that is where it is.</summary>
    private void ObserveReturnedTitle()
    {
        if (_resume is { Exact: null, Remembered: null })
        {
            // Use the queue's normalized path, as in the original snapshot.
            if (!Vm.IsPaused && _playlist?.Current is { } row)
                _queueResume.LocalPlayed(row, Vm.Position);
            if (!Vm.IsPaused && _currentPath is { } path)
                _history.PublicPlaybackAdvanced(path, Vm.Position);
            _queueReturn.Plays(Vm.Position, Vm.Duration, keepsPlace: _youTubeVideo is not { CanResume: false });
        }
    }

    Playlist? IQueueReturnPlayer.Queue => _playlist;
    Playlist? IQueueReturnPlayer.ParkedQueue => _lanes.Parked?.Queue;
    ParkedLane? IQueueReturnPlayer.Parked => _lanes.Parked;
    ParkedLane IQueueReturnPlayer.Waiting(WaitingTitle title) => WaitingLane(title);

    void IQueueReturnPlayer.PutBack(ParkedLane queue, bool parked)
    {
        if (parked)
        {
            _lanes.PutBack(queue);
            return;
        }
        if (_currentPath is not null)
            Unload();
        _lanes.Open(queue.Lane, inQueue: false, front: null);
        _playlist = queue.Queue;
        (_repeat, _shuffle) = (queue.Repeat, queue.Shuffle);
        _currentPath = queue.Source;
        RebuildUpNext();
        ApplyMediaPresence();
        MediaControlPlaylistChanged?.Invoke(this, EventArgs.Empty);
    }

    string? IQueueReturnPlayer.Shown => _currentPath;
    bool IQueueReturnPlayer.Active => MediaActive;
    double? IQueueReturnPlayer.Place => _resume.Left(Vm.HasMedia, Vm.Position, Vm.Duration);
    int IQueueReturnPlayer.Choice => _opens.Choice;
    FilmLeft? IQueueReturnPlayer.Left => new(LookNow(), _filmTracks.ByHand);

    bool IQueueReturnPlayer.Load(JellyfinPlayback playback, bool paused, bool keepPage, FilmLeft? left)
    {
        if (left is null)
            return LoadReturned(playback, paused, keepPage);
        _filmTracks.Resumes(left);
        _lookAgain = left.Look;
        try { return LoadReturned(playback, paused, keepPage); }
        finally { _lookAgain = null; }
    }

    private bool LoadReturned(JellyfinPlayback playback, bool paused, bool keepPage)
    {
        if (!paused)
        {
            PlayJellyfin(playback, keepPage);
            return _currentPath == playback.Stream && MediaActive;
        }
        bool stay = keepPage && _navigation.HistoryOpen; // somebody reads there, or types
        if (stay)
            _navigation.ShowHistory(active: true);
        Vm.Pause(); // before the file is there, so that it never starts
        _awaitingPlay = false; // OpenMedia would end that pause
        _opens.OpenOnPage(stay, () => OpenMedia(playback.Stream, fromStart: true));
        if (_currentPath != playback.Stream || !MediaActive)
        {
            if (stay)
                _navigation.Closed();
            Vm.Play(); // it did not open, and the viewer has been told
            return false;
        }
        Vm.ApplyNfoTitle(playback.Title);
        _awaitingPlay = true;
        if (playback.Start > 0)
            _resume.Exact = playback.Start;
        _jellyfin?.Watch(playback, begins: false); // from the first Play
        return true;
    }

    void IQueueReturnPlayer.ShowWaiting(string row)
    {
        Playlist? queue = _playlist;
        Unload();
        _playlist = queue;
        _currentPath = row;
        RebuildUpNext();
        ApplyMediaPresence();
    }

    void IQueueReturnPlayer.Renamed(string row) => _currentPath = row;

    void IQueueReturnPlayer.GoOn()
    {
        if (!Vm.HasMedia || Vm.Position >= Vm.Duration - 1.0) // else the viewer went back in it meanwhile
            MoveOn();
    }

    void IQueueReturnPlayer.Refresh()
    {
        RebuildUpNext();
        ApplyPage();
    }

    void IQueueReturnPlayer.Say(string message) => ShowToast(message, TimeSpan.FromSeconds(7)); // more to read than usual

    /// <summary>The entry that came back plays now, so from here on it counts as watched.</summary>
    private void NoticePlay()
    {
        if (Vm.HasMedia && !Vm.IsPaused)
            _awaitingPlay = false;
    }

    private void OnHistoryRemoved(IReadOnlyCollection<string> paths)
    {
        _queueReturn.HistoryRemoved(paths, _lanes.Parked);
        _lanes.HistoryRemoved(paths);
        if (_currentPath is { } open && paths.Contains(open, StringComparer.OrdinalIgnoreCase))
            ForgetPageStart();
    }

    private void SaveQueueForNextStart()
    {
        if (_queueSaveStarted)
            return;
        _queueSaveStarted = true;
        try
        {
            // The place to start from holds until the file is there to be moved to it. libmpv can report a place a
            // little past the end.
            double? position = null;
            if (!_queueResume.ContinuesLocal && _history.KeptPlace is { } kept)
                position = kept; // what comes back starts from the place in the queue, not the one in History
            else if (_currentPath is { } page && IsYouTube(page))
                position = _resume.ForNextStart(_youTubeVideo, Vm.HasMedia, Vm.Position, Vm.Duration, _queueResume.ReachedEnd,
                    _history.Get(page)?.Position, _openedBeforeHistory);
            else if (_resume.Exact is > 0)
                position = _resume.Exact;
            else if (Vm.HasMedia)
                position = Vm.Duration > 0 ? Math.Min(Vm.Position, Vm.Duration) : Vm.Position;
            FrontQueue? waiting = _queueReturn.Close(_lanes.Parked, _lanes.Active, _autoAdvance,
                _lanes.Parked is { Position: null } parked ? _history.Get(parked.Source)?.Position : null,
                startsAt: position, kept: _history.KeptPlace);
            _queueResume.Quit(
                waiting ?? (QueueWaits && _playlist is { } stopped
                    ? FrontQueue.Stopped(stopped, _history.Get(_currentPath!)?.Position, _autoAdvance, _lanes.Active)
                    : new FrontQueue(_playlist, MediaActive ? _currentPath : null, position, _autoAdvance, _lanes.Active)),
                _history.Private, App.Settings.Current.ResumePlayback, QueueSaveLimit);
        }
        catch (Exception ex) { Log.Exception("player shutdown: save the queue", ex); }
    }

    internal System.Threading.Tasks.Task? PrivateTrashAtClose =>
        _history.Private ? HistorySurface.ConfirmedTrash : null;

    internal async System.Threading.Tasks.Task SaveQueueWhileTrashFinishes(System.Threading.Tasks.Task trash)
    {
        _queueTimer?.Stop();
        SaveQueueForNextStart();
        try { await trash.WaitAsync(QueueSaveLimit); }
        catch (TimeoutException) { }
        await System.Threading.Tasks.Task.Run(_queueResume.Finish);
        _queueSaveFinished = true;
    }

    private void FinishQueueSave()
    {
        if (!_queueSaveFinished)
        {
            Log.Step("player shutdown: waiting for the queue");
            _queueResume.Finish();
        }
        _queueResume.Dispose();
    }
}

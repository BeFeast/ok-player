using System;
using System.Collections.Generic;
using OkPlayer.App.Services;
using OkPlayer.Core.Ffi;

namespace OkPlayer.App.Views;

/// <summary>Up Next across a restart of the player: the queue in front when the window closes comes back paused in
/// the next start that opens nothing else.</summary>
public sealed partial class PlayerView
{
    /// <summary>How long closing the player may wait for the queue: its media may be on a drive that sleeps.</summary>
    private static readonly TimeSpan QueueSaveLimit = TimeSpan.FromSeconds(1.5);

    private readonly QueueResume _queueResume = new(AppFolder(Environment.SpecialFolder.ApplicationData), Log.Warn);
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _queueTimer;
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

    private void ShowSavedQueue(ResumedQueue queue)
    {
        if (queue.Playlist.Current is not { } current || MediaActive || _history.Private
            || !App.Settings.Current.ResumePlayback)
            return;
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
        RebuildUpNext();
    }

    /// <summary>The entry that came back plays now, so from here on it counts as watched.</summary>
    private void NoticePlay()
    {
        if (Vm.HasMedia && !Vm.IsPaused)
            _awaitingPlay = false;
    }

    private void OnHistoryRemoved(IReadOnlyCollection<string> paths)
    {
        _queueResume.HistoryRemoved(paths, _playlist);
        _lanes.HistoryRemoved(paths);
    }

    private void SaveQueueForNextStart()
    {
        try
        {
            // The place to start from holds until the file is there to be moved to it. libmpv can report a place a
            // little past the end.
            double? position = null;
            if (_history.KeptPlace is { } kept)
                position = kept; // what comes back starts from the place in the queue, not the one in History
            else if (_resume.Exact is > 0)
                position = _resume.Exact;
            else if (Vm.HasMedia)
                position = Vm.Duration > 0 ? Math.Min(Vm.Position, Vm.Duration) : Vm.Position;
            _queueResume.Quit(
                new FrontQueue(_playlist, MediaActive ? _currentPath : null, position, _autoAdvance, _lanes.Active),
                _history.Private, App.Settings.Current.ResumePlayback, QueueSaveLimit);
        }
        catch (Exception ex) { Log.Exception("player shutdown: save the queue", ex); }
    }

    private void FinishQueueSave()
    {
        Log.Step("player shutdown: waiting for the queue");
        _queueResume.Finish();
        _queueResume.Dispose();
    }
}
